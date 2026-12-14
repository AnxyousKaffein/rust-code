//! Session execution for the native preview server.
//!
//! Ports the slice of the TS session runner the preview needs: reload durable history,
//! deliver the next promotable inbox batch, then run model steps through `opencode-ai`.
//! Each model step is one `llm.stream`-equivalent call that continues from reloaded
//! history; tool calls execute here against the executable tools the preview registers
//! (`echo` for now), settle into the assistant message, and the reply goes back as a tool
//! result message for the next step — the TS `needsContinuation` loop, bounded by the
//! agent's step allowance. There is no in-memory tool loop across drains: every step
//! reloads history, exactly like TS.

use std::collections::HashMap;

use base64::Engine as _;
use hyper::body::Bytes;
use indexmap::IndexMap;
use opencode_ai::providers::openai_compatible::OpenAiCompatible;
use opencode_ai::{
    AssistantContentPart, AssistantMessage, Client, FinishReason, MediaAsset, MediaPart, Message, ReasoningPart,
    Request, StreamEvent, SystemPart, TextPart, Tool, ToolCallPart, ToolFailure, ToolResultPart, ToolResultValue,
    UserContentPart,
};
use opencode_api_types::{
    ModelRef, PermissionRuleset, SessionCreatedDurable, SessionDeletedDurable, SessionInfoOutcome,
    SessionMessageAssistant, SessionMessageAssistantContentItem, SessionMessageAssistantFinish,
    SessionMessageAssistantReasoning, SessionMessageAssistantText, SessionMessageAssistantTime,
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageAssistantToolTime, SessionMessageIdle,
    SessionMessageInfo, SessionMessageToolStateCompleted, SessionMessageToolStateError, SessionReasoningDelta,
    SessionReasoningEnded, SessionReasoningStarted, SessionReasoningStartedData, SessionStepEnded,
    SessionStepEndedData, SessionStepFailed, SessionStepFailedData, SessionStepFirstToken, SessionStepFirstTokenData,
    SessionStepStarted, SessionStepStartedData, SessionStepStreamed, SessionStructuredError, SessionTextDelta,
    SessionTextDeltaData, SessionTextEnded, SessionTextStarted, SessionTextStartedData, SessionToolCalled,
    SessionToolCalledData, SessionToolDurable, SessionToolDurableData, SessionToolFailed, SessionToolFailedData,
    SessionToolInputDelta, SessionToolInputDeltaData, SessionToolInputEnded, SessionToolInputEndedData,
    SessionToolInputStarted, SessionToolInputStartedData, SessionToolProgress, SessionToolProgressData,
    SessionToolSuccess, SessionToolSuccessData, TokenUsageInfo, TokenUsageInfoCache, ToolContent, ToolTextContent, tag,
};
use opencode_util::time::now_ms;
use tokio::sync::watch;

use super::coordinator::Promotable;
use super::event_bus::EventBus;
use super::session_store::Store;

/// The slice of one busy period the store must record when the drain settles.
pub(super) enum DrainOutcome {
    /// Nothing was promotable; the session is idle again without any model call.
    Idle,
    /// At least one model step ran (or failed into a recorded assistant error). The drain
    /// already persisted the replies and the session totals; this only marks that work happened.
    Stepped,
}

/// Default step allowance for an agent without an explicit `steps` (TS `Agent.Info.steps`).
const DEFAULT_STEPS: usize = 25;

/// Resolve a session's configured provider against `OPENCODE_CONFIG_CONTENT`.
///
/// The fixture and local-dev configuration uses the same shape as the TypeScript config:
/// `providers.<id>.settings.{apiKey, baseURL}` plus `providers.<id>.package`. Only the
/// OpenAI-compatible chat-completions wire is supported by the preview; any other package is
/// reported loudly instead of falling back to TypeScript.
/// Build the configured OpenAI-compatible provider handle for a model ref.
pub(super) fn provider_for(
    session_model: &ModelRef,
    config: &serde_json::Value,
) -> Result<opencode_ai::providers::openai_compatible::OpenAiCompatible, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config.get("package").and_then(serde_json::Value::as_str).unwrap_or("");
    if package != "@opencode/ai/providers/openai-compatible" {
        return Err(format!(
            "provider `{provider_id}` uses package `{package}`, which the native preview server does not support yet"
        ));
    }
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    let base_url = settings
        .get("baseURL")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("provider `{provider_id}` has no settings.baseURL"))?
        .to_owned();
    let api_key = settings.get("apiKey").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let provider = OpenAiCompatible::with_id(provider_id, base_url);
    Ok(match api_key {
        Some(key) => provider.api_key(key),
        None => provider,
    })
}

pub(super) fn model_for(session_model: &ModelRef, config: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config.get("package").and_then(serde_json::Value::as_str).unwrap_or("");
    if package != "@opencode/ai/providers/openai-compatible" {
        return Err(format!(
            "provider `{provider_id}` uses package `{package}`, which the native preview server does not support yet"
        ));
    }
    let provider = provider_for(session_model, config)?;
    Ok(provider.model(session_model.id.clone()))
}

/// Declared input modalities for a configured model (`capabilities.input`), defaulting
/// to the TS `Capabilities.default` (`text`, `image`) when the config omits them.
pub(super) fn model_input_modalities(session_model: &ModelRef, config: &serde_json::Value) -> Vec<String> {
    let provider_id = session_model.provider_id.as_str();
    let found = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .and_then(|provider| provider.get("models"))
        .and_then(|models| models.get(session_model.id.as_str()))
        .and_then(|model| model.get("capabilities"))
        .and_then(|caps| caps.get("input"))
        .and_then(serde_json::Value::as_array);
    match found {
        Some(items) => items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect(),
        None => vec!["text".to_owned(), "image".to_owned()],
    }
}

/// The executable tools the preview registers for a step, mirroring the TS tool registry's
/// captured snapshot for this request: `read`, `shell`, `write`, `edit`, `glob`, `grep`, `patch`, and `skill`, each scoped
/// to the session location. Together they prove the full loop (definitions advertised,
/// calls executed, results persisted and sent back to the model).
static ACTIVE_RULESET: std::sync::OnceLock<PermissionRuleset> = std::sync::OnceLock::new();

fn active_ruleset() -> PermissionRuleset {
    ACTIVE_RULESET.get().cloned().unwrap_or_default()
}

thread_local! {
    /// Automation unattended mode: `ask` resolves to allow (TS unattended
    /// policy), only an explicit `deny` blocks tool execution.
    static UNATTENDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Continuation-step publication suppression: TS reuses one logical step
    /// (same assistant ID, `startAssistant` already marked) across tool
    /// continuations, so the follow-up attempt publishes no new
    /// `step.started/first-token/text.*`. The preview drain still persists a
    /// second assistant message (probes count it); only its step/text
    /// publication is suppressed, matching TS observable events.
    static SUPPRESS_STEP_PUBLICATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn step_publication_suppressed() -> bool {
    SUPPRESS_STEP_PUBLICATION.with(|flag| flag.get())
}

/// Runs `future` with unattended permission mode on this thread.
pub(super) async fn with_unattended<R>(future: impl std::future::Future<Output = R>) -> R {
    UNATTENDED.with(|flag| flag.set(true));
    let outcome = future.await;
    UNATTENDED.with(|flag| flag.set(false));
    outcome
}

/// Store of the current drain (for background-shell completion notices).
static ACTIVE_STORE: std::sync::OnceLock<Store> = std::sync::OnceLock::new();

pub(super) fn active_store_for_synthetic() -> Option<Store> {
    ACTIVE_STORE.get().cloned()
}

/// Coordinator of the current drain (for background-shell completion wakes).
static ACTIVE_COORDINATOR: std::sync::OnceLock<super::coordinator::Coordinator> = std::sync::OnceLock::new();

pub(super) fn active_coordinator() -> Option<super::coordinator::Coordinator> {
    ACTIVE_COORDINATOR.get().cloned()
}

pub(super) fn set_active_coordinator(coordinator: &super::coordinator::Coordinator) {
    let _ = ACTIVE_COORDINATOR.set(coordinator.clone());
}

/// Ask context for the current drain (session + interrupt watch + bus),
/// captured so tool closures can register interactive asks and await replies.
static ACTIVE_ASK: std::sync::OnceLock<std::sync::Mutex<(String, tokio::sync::watch::Receiver<bool>, EventBus)>> =
    std::sync::OnceLock::new();

fn active_ask() -> Option<(String, tokio::sync::watch::Receiver<bool>, EventBus)> {
    ACTIVE_ASK.get().and_then(|mutex| mutex.lock().ok().map(|guard| guard.clone()))
}

pub(super) fn active_ask_pub() -> Option<(String, tokio::sync::watch::Receiver<bool>, EventBus)> {
    active_ask()
}

/// Per-session process environment captured for the current drain (TS
/// `SessionEnvironment`): applied to shell commands via `Command::env`.
static ACTIVE_ENV: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
    std::sync::OnceLock::new();

pub(super) fn active_env_pub() -> std::collections::HashMap<String, String> {
    active_env()
}

fn active_env() -> std::collections::HashMap<String, String> {
    ACTIVE_ENV.get().and_then(|mutex| mutex.lock().ok().map(|guard| guard.clone())).unwrap_or_default()
}

/// TS `Tool.snapshot` placement for the preview (session path only):
/// `codemode: false` tools stay direct; pinned tools offer only via `execute`
/// when `full` (flag on and `execute` not denied). MCP servers stay direct
/// outside the flag-off path, as today.
fn tool_placement(name: &str, full: bool) -> bool {
    if !full {
        return false;
    }
    matches!(name, "read" | "shell" | "write" | "edit" | "patch" | "skill")
}

/// Cold-run host for one standalone tool: rows the call in the recorder,
/// executes the captured `Tool`, settles success/error, collects files.
fn codemode_host(
    tool: Tool,
    recorder: std::sync::Arc<super::codemode::Recorder>,
    progress: Option<std::sync::Arc<dyn Fn(serde_json::Value) + Send + Sync>>,
    hook_plugins: Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>>,
    hook_ctx: HookCtx,
) -> psychoscript::HostValue {
    let name = tool.name().to_owned();
    psychoscript::HostFunction::new_async(move |args: Vec<psychoscript::HostValue>, _call: psychoscript::Call| {
        let tool = tool.clone();
        let recorder = recorder.clone();
        let name = name.clone();
        let progress = progress.clone();
        let hook_plugins = hook_plugins.clone();
        let hook_ctx = hook_ctx.clone();
        async move {
            let mut input = args
                .first()
                .and_then(super::automation_code::json_from_host_pub)
                .unwrap_or(serde_json::Value::Object(Default::default()));
            // TS Code Mode shell input omits `background`/`timeout`
            // (`CodeModeInput`): inside `execute` those fields are ignored,
            // so the command runs in the foreground to completion (no
            // background notice, no separate completion notification).
            if name == "shell"
                && let Some(object) = input.as_object_mut()
            {
                object.remove("background");
                object.remove("timeout");
            }
            // `execute.before` hooks (TS fires them inside the tool
            // execution, Code Mode included): may rewrite input or reject.
            for plugin in hook_plugins.iter().filter(|p| p.hooks.iter().any(|h| h == "execute.before")) {
                let payload = serde_json::json!({
                    "tool": name,
                    "codemode": true,
                    "sessionID": hook_ctx.session_id,
                    "agent": hook_ctx.agent,
                    "messageID": hook_ctx.message_id(),
                    "id": "",
                    "input": input.clone(),
                });
                match plugin.call_hook("execute.before", payload).await {
                    Ok(mutated) => {
                        if let Some(next) = mutated.get("input").cloned() {
                            input = next;
                        }
                    }
                    Err(message) => {
                        return Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(message))));
                    }
                }
            }
            let index = recorder.start(&name, &input);
            if let Some(sink) = &progress {
                let rows: Vec<serde_json::Value> = recorder
                    .rows
                    .lock()
                    .map(|guard| {
                        guard
                            .iter()
                            .map(|row| {
                                let mut call = serde_json::json!({ "tool": row.tool, "status": row.status });
                                if let Some(row_input) = &row.input {
                                    call["input"] = row_input.clone();
                                }
                                call
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                sink(serde_json::json!({ "toolCalls": rows }));
            }
            // Inner tool progress is not forwarded raw: TS turns it into
            // Code Mode `toolCalls` rows (hooks), which the start/settle
            // publications above/below already emit. Forwarding e.g.
            // `{shellID}` would leak it as exterior `execute` metadata.
            let ctx = opencode_ai::ToolExecuteContext {
                id: format!("cmcall_{}", opencode_api::id::ascending()),
                name: name.clone(),
                namespace: None,
                progress: None,
            };
            let result = tool.execute_one(input.clone(), ctx).await;
            // `execute.after` hooks observe (and may rewrite) the settled
            // result, success or error alike (TS `complete`/`fail`).
            for plugin in hook_plugins.iter().filter(|p| p.hooks.iter().any(|h| h == "execute.after")) {
                let (status, result_json) = match &result {
                    Ok(opencode_ai::ToolResultValue::Text { value }) => {
                        ("completed", serde_json::json!({ "content": value.clone() }))
                    }
                    Ok(opencode_ai::ToolResultValue::Json { value }) => {
                        ("completed", serde_json::json!({ "output": value.clone() }))
                    }
                    Ok(opencode_ai::ToolResultValue::Content { value }) => {
                        ("completed", serde_json::json!({ "content": value.clone() }))
                    }
                    Ok(opencode_ai::ToolResultValue::Error { value }) => {
                        ("error", serde_json::json!({ "message": value.clone() }))
                    }
                    Err(failure) => ("error", serde_json::json!({ "message": failure.message.clone() })),
                };
                let payload = serde_json::json!({
                    "tool": name,
                    "codemode": true,
                    "sessionID": hook_ctx.session_id,
                    "agent": hook_ctx.agent,
                    "messageID": hook_ctx.message_id(),
                    "id": "",
                    "input": input,
                    "status": status,
                    "result": result_json,
                });
                let _ = plugin.call_hook("execute.after", payload).await;
            }
            // TS `resultValue`: declared `output` wins; otherwise the text of
            // the content parts joined by \n (empty -> null). The preview
            // tools return `{output: ...}` / text / content, mapped here.
            match result {
                Ok(opencode_ai::ToolResultValue::Error { value }) => {
                    recorder.settle(index, false);
                    Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(value))))
                }
                Ok(opencode_ai::ToolResultValue::Json { value }) => {
                    recorder.settle(index, true);
                    if let Some(sink) = &progress {
                        let rows: Vec<serde_json::Value> = recorder
                            .rows
                            .lock()
                            .map(|guard| {
                                guard
                                    .iter()
                                    .map(|row| {
                                        let mut call = serde_json::json!({ "tool": row.tool, "status": row.status });
                                        if let Some(row_input) = &row.input {
                                            call["input"] = row_input.clone();
                                        }
                                        call
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        sink(serde_json::json!({ "toolCalls": rows }));
                    }
                    let projected = match value.get("output") {
                        Some(serde_json::Value::String(text)) => {
                            super::automation_code::host_from_json_pub(&serde_json::json!(text))
                        }
                        Some(other) => super::automation_code::host_from_json_pub(other),
                        None => super::automation_code::host_from_json_pub(&value),
                    };
                    Ok(projected)
                }
                Ok(opencode_ai::ToolResultValue::Text { value }) => {
                    recorder.settle(index, true);
                    Ok(psychoscript::HostValue::String(psychoscript::HostString::from(value.as_str())))
                }
                Ok(opencode_ai::ToolResultValue::Content { value }) => {
                    recorder.settle(index, true);
                    let mut text = String::new();
                    for part in value {
                        match part {
                            opencode_ai::ToolResultContentPart::Text { text: part_text } => text.push_str(&part_text),
                            opencode_ai::ToolResultContentPart::File { uri, data, mime, filename } => {
                                let mut file = serde_json::Map::new();
                                file.insert("mime".into(), serde_json::json!(mime));
                                if let Some(data) = data {
                                    file.insert("data".into(), serde_json::json!(data));
                                }
                                if let Some(filename) = filename {
                                    file.insert("name".into(), serde_json::json!(filename));
                                }
                                if let Some(uri) = uri {
                                    file.insert("uri".into(), serde_json::json!(uri));
                                }
                                if let Ok(mut files) = recorder.files.lock() {
                                    files.push(serde_json::Value::Object(file));
                                }
                            }
                        }
                    }
                    Ok(psychoscript::HostValue::String(psychoscript::HostString::from(text.as_str())))
                }
                Err(failure) => {
                    recorder.settle(index, false);
                    Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(failure.message))))
                }
            }
        }
    })
    .into()
}

/// TS `execute` tool (full mode only): fresh program per call over the
/// codemode-placed tools. Inner progress forwards to the execute call.
/// Cold MCP host for `execute`: one namespaced tool (`tools.<server>.<tool>`)
/// executing through the same `mcp::call_tool` routing as the direct tools,
/// with recorder rows and progress forwarding like builtin hosts.
fn codemode_mcp_host(
    server: String,
    tool_name: String,
    recorder: std::sync::Arc<super::codemode::Recorder>,
    progress: Option<std::sync::Arc<dyn Fn(serde_json::Value) + Send + Sync>>,
) -> psychoscript::HostValue {
    let qualified = format!("{server}.{tool_name}");
    psychoscript::HostFunction::new_async(move |args: Vec<psychoscript::HostValue>, _call: psychoscript::Call| {
        let server = server.clone();
        let tool_name = tool_name.clone();
        let qualified = qualified.clone();
        let recorder = recorder.clone();
        let progress = progress.clone();
        async move {
            let input = args
                .first()
                .and_then(super::automation_code::json_from_host_pub)
                .unwrap_or(serde_json::Value::Object(Default::default()));
            let index = recorder.start(&qualified, &input);
            if let Some(sink) = &progress {
                let rows: Vec<serde_json::Value> = recorder
                    .rows
                    .lock()
                    .map(|guard| {
                        guard
                            .iter()
                            .map(|row| {
                                let mut call = serde_json::json!({ "tool": row.tool, "status": row.status });
                                if let Some(row_input) = &row.input {
                                    call["input"] = row_input.clone();
                                }
                                call
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                sink(serde_json::json!({ "toolCalls": rows }));
            }
            match super::mcp::call_tool(&server, &tool_name, input).await {
                Ok(result) => {
                    recorder.settle(index, true);
                    if let Some(sink) = &progress {
                        let rows: Vec<serde_json::Value> = recorder
                            .rows
                            .lock()
                            .map(|guard| {
                                guard
                                    .iter()
                                    .map(|row| {
                                        let mut call = serde_json::json!({ "tool": row.tool, "status": row.status });
                                        if let Some(row_input) = &row.input {
                                            call["input"] = row_input.clone();
                                        }
                                        call
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        sink(serde_json::json!({ "toolCalls": rows }));
                    }
                    // TS `resultValue` for MCP: declared output wins, else text.
                    let content = result
                        .get("content")
                        .and_then(serde_json::Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|part| {
                                    part.get("text").and_then(serde_json::Value::as_str).map(ToOwned::to_owned)
                                })
                                .collect::<Vec<_>>()
                                .join("")
                        })
                        .unwrap_or_default();
                    if result.get("isError").and_then(serde_json::Value::as_bool).unwrap_or(false)
                        && !content.is_empty()
                    {
                        Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(content))))
                    } else {
                        Ok(psychoscript::HostValue::String(psychoscript::HostString::from(content.as_str())))
                    }
                }
                Err(message) => {
                    recorder.settle(index, false);
                    Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(message))))
                }
            }
        }
    })
    .into()
}

/// Hook firing context for one drain (TS `Call`): session, agent, and the
/// current assistant message id (updated per step by the drain).
#[derive(Clone)]
struct HookCtx {
    session_id: String,
    agent: String,
    message_id: std::sync::Arc<std::sync::Mutex<String>>,
}

impl HookCtx {
    fn message_id(&self) -> String {
        self.message_id.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

fn execute_tool(
    root: &str,
    ruleset: PermissionRuleset,
    entries: Vec<super::codemode::CatalogEntry>,
    session_id: &str,
    agent: &str,
    message_id: std::sync::Arc<std::sync::Mutex<String>>,
) -> Tool {
    let root = root.to_owned();
    let session_id = session_id.to_owned();
    let agent = agent.to_owned();
    Tool::raw(
        "execute",
        "Run JavaScript in a confined Code Mode runtime to work with files and data, script tool calls and HTTP requests, and compose results.\nSend plain JavaScript exactly as written: no code fence, JSON or other wrapper.\nEach call is a fresh program; nothing carries over from earlier calls.\n`fetch` does HTTP; `Bun.file`, `Bun.write` and `Bun.Glob` replace Node's `fs`. No imports or timers (no `setTimeout` or sleep). All other external access is via `tools`.\nInside `execute`, call only tools listed in the Code Mode catalog instructions or returned by `search`, via `tools` with their exact paths and signatures; ignore tools shown outside that catalog, which this runtime lacks. Don't infer or normalize names; keep bracket notation like `tools.<namespace>[\"tool-name\"](input)`.\nPrefer an explicit `return`; if omitted, the final top-level expression becomes the result.\nAwait every call whose completion matters; pending calls are interrupted when the script ends. Do as much as you can in one script: independent calls together with `Promise.allSettled`, dependent steps in order.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "code": { "type": "string", "description": "JavaScript program to run" }
            },
            "required": ["code"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, ctx| {
        let root = root.clone();
        let ruleset = ruleset.clone();
        let entries = entries.clone();
        let hook_ctx = HookCtx {
            session_id: session_id.to_owned(),
            agent: agent.to_owned(),
            message_id: message_id.clone(),
        };
        async move {
            let code = input.get("code").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let recorder = std::sync::Arc::new(super::codemode::Recorder::new());
            let hook_plugins = super::plugin::loaded_locals(&root).await;
            let hosts: Vec<(String, psychoscript::HostValue)> = preview_tools_raw(&root)
                .into_iter()
                .filter(|tool| tool_placement(tool.name(), true))
                .map(|tool| {
                    let host = codemode_host(
                        tool.clone(),
                        recorder.clone(),
                        ctx.progress.clone(),
                        hook_plugins.clone(),
                        hook_ctx.clone(),
                    );
                    (tool.name().to_owned(), host)
                })
                .collect();
            let _ = &ruleset;
            // MCP namespaces (TS `tools.<server>.<tool>`) from connected servers.
            let mut namespace_hosts: Vec<(String, Vec<(String, psychoscript::HostValue)>)> = Vec::new();
            if let Some(guard) = super::mcp::servers_try_lock() {
                let mut by_server: std::collections::BTreeMap<String, Vec<(String, psychoscript::HostValue)>> =
                    std::collections::BTreeMap::new();
                for (_effective, server, tool_name, _description, _schema) in guard {
                    let host = codemode_mcp_host(server.clone(), tool_name.clone(), recorder.clone(), ctx.progress.clone());
                    by_server.entry(server).or_default().push((tool_name, host));
                }
                namespace_hosts = by_server.into_iter().collect();
            }
            let value =
                super::codemode::run_execute(&code, &entries, hosts, namespace_hosts, &recorder, Some(&root)).await;
            Ok(value)
        }
    })
}

/// Filters a tool list to the TS `full` placement (direct vs execute-only),
/// plus the `execute` tool itself when placed. MCP direct tools stay direct
/// (placement only covers preview builtins; MCP namespaces are catalog-only
/// guidance in this slice).
fn apply_codemode_placement(
    tools: Vec<Tool>,
    root: &str,
    ruleset: &PermissionRuleset,
    full: bool,
    hook_ctx: HookCtx,
) -> Vec<Tool> {
    if !full {
        return tools;
    }
    let standalone: Vec<(String, String, String)> = tools
        .iter()
        .filter(|tool| tool_placement(tool.name(), true))
        .map(|tool| (tool.name().to_owned(), tool.name().to_owned(), tool.description().to_owned()))
        .collect();
    let (catalog, entries) = super::codemode::build_catalog(&standalone, &std::collections::BTreeMap::new());
    let _ = catalog;
    let mut out: Vec<Tool> = tools.into_iter().filter(|tool| !tool_placement(tool.name(), true)).collect();
    out.push(execute_tool(
        root,
        ruleset.clone(),
        entries,
        &hook_ctx.session_id,
        &hook_ctx.agent,
        hook_ctx.message_id.clone(),
    ));
    out
}

fn preview_tools(root: &str, ruleset: &PermissionRuleset) -> Vec<Tool> {
    let _ = ACTIVE_RULESET.set(ruleset.clone());
    let mut tools = preview_tools_raw(root);
    // MCP tools from connected servers register as direct namespaced tools
    // (`<server>_<tool>`), like TS Code Mode direct exposure when not via execute.
    // The connected set is snapshotted synchronously via blocking lock try.
    if let Some(guard) = super::mcp::servers_try_lock() {
        for (effective, server, tool_name, description, schema) in guard {
            let server_name = server.clone();
            let raw_name = tool_name.clone();
            let effective_name = effective.clone();
            tools.push(Tool::raw(effective.clone(), description, schema).execute(move |input, _ctx| {
                let server_name = server_name.clone();
                let raw_name = raw_name.clone();
                let effective_name = effective_name.clone();
                async move {
                    assert_permission(&effective_name, "*").await?;
                    match super::mcp::call_tool(&server_name, &raw_name, input.clone()).await {
                        Ok(result) => {
                            let content = result
                                .get("content")
                                .and_then(serde_json::Value::as_array)
                                .map(|parts| {
                                    parts
                                        .iter()
                                        .filter_map(|part| {
                                            part.get("text").and_then(serde_json::Value::as_str).map(ToOwned::to_owned)
                                        })
                                        .collect::<Vec<_>>()
                                        .join("")
                                })
                                .unwrap_or_default();
                            if result.get("isError").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                                return Err(ToolFailure::new(if content.is_empty() {
                                    format!("MCP tool {effective_name} failed")
                                } else {
                                    content
                                }));
                            }
                            Ok(serde_json::json!({ "type": "text", "text": content }))
                        }
                        Err(message) => Err(ToolFailure::new(message)),
                    }
                }
            }));
        }
    }
    tools
}

/// Executable preview tools for automation Code hosts (builtins only; MCP
/// tools route through `mcp::call_tool` in the host).
pub(super) fn preview_tools_for_automation(root: &str, _ruleset: &PermissionRuleset) -> Vec<Tool> {
    preview_tools_raw(root).into_iter().filter(|tool| tool.is_executable()).collect()
}

fn preview_tools_with_env(
    root: &str,
    ruleset: &PermissionRuleset,
    session_id: &str,
    interrupted: &tokio::sync::watch::Receiver<bool>,
    bus: &EventBus,
    store: &Store,
) -> Vec<Tool> {
    let _ = ACTIVE_STORE.set(store.clone());
    let ask_mutex = ACTIVE_ASK.get_or_init(|| std::sync::Mutex::new((String::new(), interrupted.clone(), bus.clone())));
    if let Ok(mut guard) = ask_mutex.lock() {
        *guard = (session_id.to_owned(), interrupted.clone(), bus.clone());
    }
    let env_map = super::environments();
    let captured = {
        // try_lock keeps tool construction synchronous; the map is only written
        // by the environment endpoint between drains.
        match env_map.try_lock() {
            Ok(guard) => guard.get(session_id).cloned().unwrap_or_default(),
            Err(_) => std::collections::HashMap::new(),
        }
    };
    let mutex = ACTIVE_ENV.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut guard) = mutex.lock() {
        *guard = captured;
    }
    preview_tools(root, ruleset)
}

/// TS `Tool.codeModeAvailable`: `execute` reachable when no matching rule
/// denies it for the wildcard resource (last-match-wins over the ruleset).
fn code_mode_available(ruleset: &PermissionRuleset) -> bool {
    permission_effect(ruleset, "execute", "*") != "deny"
}

/// Session tools with Code Mode placement (TS `registry.snapshot` subset):
/// `full` = `full_codemode` flag on (local default) and `execute` not denied;
/// placed tools move behind `execute`, the rest stay direct.
async fn preview_tools_async(
    root: &str,
    ruleset: &PermissionRuleset,
    session_id: &str,
    interrupted: &tokio::sync::watch::Receiver<bool>,
    bus: &EventBus,
    store: &Store,
    hook_ctx: &HookCtx,
) -> Vec<Tool> {
    let mut tools = preview_tools_with_env(root, ruleset, session_id, interrupted, bus, store);
    // Tools registered by executed local plugins (TS tool registry): direct,
    // permission-checked by tool name, executed through the plugin session.
    for loaded in super::plugin::loaded_locals(root).await {
        for tool in &loaded.tools {
            let loaded = loaded.clone();
            let name = tool.id.clone();
            tools.push(Tool::raw(name.clone(), tool.description.clone(), tool.input_schema.clone()).execute(
                move |input, _ctx| {
                    let loaded = loaded.clone();
                    let name = name.clone();
                    async move {
                        assert_permission(&name, "*").await?;
                        match loaded.call_tool(&name, input).await {
                            Ok(value) => Ok(value),
                            Err(message) => Err(ToolFailure::new(message)),
                        }
                    }
                },
            ));
        }
    }
    let tools =
        wrap_plugin_hooks(tools, root, &hook_ctx.session_id, &hook_ctx.agent, hook_ctx.message_id.clone()).await;
    let flag_on = super::flag::full_codemode_enabled(root).await;
    let full = flag_on && code_mode_available(ruleset);
    apply_codemode_placement(tools, root, ruleset, full, hook_ctx.clone())
}

/// Wraps every executable tool with the executed plugins' `execute.before`/
/// `execute.after` hooks (TS `Tool.execute` hook firing): `before` may
/// mutate `input` (and reject the call by throwing); `after` observes the
/// settled result or error and may mutate it. Hooks fire only for plugins
/// that subscribed to that name.
async fn wrap_plugin_hooks(
    tools: Vec<Tool>,
    root: &str,
    session_id: &str,
    agent: &str,
    message_id: std::sync::Arc<std::sync::Mutex<String>>,
) -> Vec<Tool> {
    let loaded = super::plugin::loaded_locals(root).await;
    if loaded.is_empty() || !loaded.iter().any(|p| !p.hooks.is_empty()) {
        return tools;
    }
    let session_id = session_id.to_owned();
    let agent = agent.to_owned();
    tools
        .into_iter()
        .map(|tool| {
            if !tool.is_executable() {
                return tool;
            }
            let definition = tool.definition().clone();
            let hooks = loaded.clone();
            let session_id = session_id.clone();
            let agent = agent.clone();
            let message_id = message_id.clone();
            Tool::raw(definition.name.clone(), definition.description.clone(), definition.input_schema.clone())
                .execute(move |input, ctx| {
                    let tool = tool.clone();
                    let hooks = hooks.clone();
                    let session_id = session_id.clone();
                    let agent = agent.clone();
                    let message_id = message_id.clone();
                    async move {
                        let name = tool.name().to_owned();
                        let mut current = input;
                        // execute.before: may rewrite input/tool or reject.
                        for plugin in hooks.iter().filter(|p| p.hooks.iter().any(|h| h == "execute.before")) {
                            let payload = serde_json::json!({
                                "tool": name,
                                "codemode": false,
                                "sessionID": session_id,
                                "agent": agent,
                                "messageID": message_id.lock().map(|g| g.clone()).unwrap_or_default(),
                                "id": ctx.id,
                                "input": current,
                            });
                            match plugin.call_hook("execute.before", payload).await {
                                Ok(mutated) => {
                                    if let Some(next) = mutated.get("input").cloned() {
                                        current = next;
                                    }
                                }
                                Err(message) => return Err(ToolFailure::new(message)),
                            }
                        }
                        let outcome_before = tool.execute_one(current.clone(), ctx).await;
                        match outcome_before {
                            Ok(value) => {
                                let mut result = value;
                                for plugin in hooks.iter().filter(|p| p.hooks.iter().any(|h| h == "execute.after")) {
                                    let payload = serde_json::json!({
                                        "tool": name,
                                        "codemode": false,
                                        "sessionID": session_id,
                                        "agent": agent,
                                        "messageID": message_id.lock().map(|g| g.clone()).unwrap_or_default(),
                                        "id": "",
                                        "input": current,
                                        "status": "completed",
                                        "result": match &result {
                                            opencode_ai::ToolResultValue::Text { value } => serde_json::json!({ "content": value.clone() }),
                                            opencode_ai::ToolResultValue::Json { value } => serde_json::json!({ "output": value.clone() }),
                                            opencode_ai::ToolResultValue::Error { value } => serde_json::json!({ "content": value.clone() }),
                                            opencode_ai::ToolResultValue::Content { value } => serde_json::json!({ "content": value.clone() }),
                                        },
                                    });
                                    if let Ok(mutated) = plugin.call_hook("execute.after", payload).await
                                        && let Some(next) = mutated.get("result").and_then(|r| r.get("content")).cloned()
                                    {
                                        result = opencode_ai::ToolResultValue::default_for(next);
                                    }
                                }
                                match result {
                                    opencode_ai::ToolResultValue::Text { value } => Ok(serde_json::json!({ "type": "text", "text": value })),
                                    opencode_ai::ToolResultValue::Json { value } => Ok(value),
                                    opencode_ai::ToolResultValue::Error { value } => Err(ToolFailure::new(value)),
                                    opencode_ai::ToolResultValue::Content { value } => Ok(serde_json::to_value(value).unwrap_or(serde_json::Value::Null)),
                                }
                            }
                            Err(failure) => {
                                for plugin in hooks.iter().filter(|p| p.hooks.iter().any(|h| h == "execute.after")) {
                                    let payload = serde_json::json!({
                                        "tool": name,
                                        "codemode": false,
                                        "sessionID": session_id,
                                        "agent": agent,
                                        "messageID": message_id.lock().map(|g| g.clone()).unwrap_or_default(),
                                        "id": "",
                                        "input": current,
                                        "status": "error",
                                        "error": { "message": failure.message },
                                    });
                                    let _ = plugin.call_hook("execute.after", payload).await;
                                }
                                Err(failure)
                            }
                        }
                    }
                })
        })
        .collect()
}

/// Cold catalog/slices for `select_system` in the drain that uses
/// `preview_tools_async` (same placement): `(catalog_text, has_codemode)`.
async fn codemode_catalog_for(root: &str, ruleset: &PermissionRuleset) -> Option<String> {
    let flag_on = super::flag::full_codemode_enabled(root).await;
    if !(flag_on && code_mode_available(ruleset)) {
        return None;
    }
    let raw = preview_tools_raw(root);
    let standalone: Vec<(String, String, String)> = raw
        .iter()
        .filter(|tool| tool_placement(tool.name(), true))
        .map(|tool| (tool.name().to_owned(), tool.name().to_owned(), tool.description().to_owned()))
        .collect();
    let (catalog, _entries) = super::codemode::build_catalog(&standalone, &std::collections::BTreeMap::new());
    Some(catalog)
}

async fn assert_permission(action: &str, resource: &str) -> Result<(), ToolFailure> {
    match permission_effect(&active_ruleset(), action, resource) {
        "allow" => Ok(()),
        "deny" => Err(ToolFailure::new(format!("Permission denied: {action}"))),
        _ if UNATTENDED.with(|flag| flag.get()) => Ok(()),
        _ => {
            // Interactive ask (TS `Permission.assert`): register a pending
            // request, publish `permission.asked`, and await the reply.
            let Some((session_id, interrupted, bus)) = active_ask() else {
                return Err(ToolFailure::new(String::from("The user declined the request")));
            };
            let id = format!("per_{}", opencode_api::id::ascending());
            let request = opencode_api_types::PermissionRequest {
                id: id.clone().into(),
                session_id: opencode_api_types::SessionID::from(session_id.clone()),
                action: action.to_owned(),
                resources: vec![resource.to_owned()],
                save: Some(vec!["*".into()]),
                metadata: None,
                source: None,
                message: None,
            };
            if let Err(message) = super::permission::register_ask(&request).await {
                return Err(ToolFailure::new(message));
            }
            super::event_bus::publish_permission_asked(&bus, &request);
            let mut interrupted = interrupted;
            match super::permission::await_decision(&id, &mut interrupted).await.as_deref() {
                Some("once") | Some("always") => Ok(()),
                Some(_) => Err(ToolFailure::new(String::from("The user declined the request"))),
                None => Err(ToolFailure::new(String::from("The user declined the request"))),
            }
        }
    }
}

/// Permission evaluation mirroring TS `PermissionPolicy.evaluate` (last-match-wins,
/// default ask) over the effective ruleset. `deny` blocks with the TS message shape;
/// `ask` without an interactive responder fails explicitly instead of silently allowing
/// (the interactive form/permission UI is a later slice).
/// Whether an explicit configured rule denies `action`/`resource`
/// (automation unattended policy: `ask` resolves to allow, `deny` blocks).
pub(super) fn permission_is_denied(ruleset: &PermissionRuleset, action: &str, resource: &str) -> bool {
    permission_effect(ruleset, action, resource) == "deny"
}

fn permission_effect(ruleset: &PermissionRuleset, action: &str, resource: &str) -> &'static str {
    for rule in ruleset.iter().rev() {
        if wildcard_match(action, &rule.action) && wildcard_match(resource, &rule.resource) {
            return match rule.effect {
                opencode_api_types::PermissionEffect::Allow => "allow",
                opencode_api_types::PermissionEffect::Deny => "deny",
                opencode_api_types::PermissionEffect::Ask | opencode_api_types::PermissionEffect::Unknown(_) => "ask",
            };
        }
    }
    "ask"
}

fn wildcard_match(input: &str, pattern: &str) -> bool {
    // Port of TS `Wildcard.match` (no case folding here; path actions on Linux hosts
    // are case-sensitive in TS too).
    let normalized = input.replace('\\', "/");
    let mut regex = String::from("^");
    let pat_owned = pattern.replace('\\', "/");
    let mut literal = String::new();
    for c in pat_owned.chars() {
        match c {
            '*' => {
                regex.push_str(&regex::escape(&literal));
                literal.clear();
                regex.push_str(".*");
            }
            '?' => {
                regex.push_str(&regex::escape(&literal));
                literal.clear();
                regex.push('.');
            }
            other => literal.push(other),
        }
    }
    regex.push_str(&regex::escape(&literal));
    // TS special-case: a trailing " .*" becomes "( .*)?".
    if let Some(stripped) = regex.strip_suffix(&regex::escape(" .*")) {
        regex = format!("{stripped}( .*)?");
    }
    regex.push('$');
    regex::Regex::new(&regex).is_ok_and(|re| re.is_match(&normalized))
}

pub(super) fn ruleset_for(
    config: &serde_json::Value,
    agent: &str,
    session_rules: Option<&PermissionRuleset>,
) -> PermissionRuleset {
    // TS builtin agents carry an allow-all default (plus *.env asks for read) as the
    // lowest layer, so configured rules only override it via last-match-wins.
    let mut rules: PermissionRuleset = super::catalogs::default_permissions_pub();
    let read = |value: &serde_json::Value| -> PermissionRuleset {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let action = item.get("action")?.as_str()?.to_owned();
                        let resource = item.get("resource")?.as_str()?.to_owned();
                        let effect = match item.get("effect")?.as_str()? {
                            "allow" => opencode_api_types::PermissionEffect::Allow,
                            "deny" => opencode_api_types::PermissionEffect::Deny,
                            _ => opencode_api_types::PermissionEffect::Ask,
                        };
                        Some(opencode_api_types::PermissionRule { action, resource, effect })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    if let Some(permissions) = config.get("permissions") {
        rules.extend(read(permissions));
    }
    if let Some(agent_permissions) =
        config.get("agents").and_then(|agents| agents.get(agent)).and_then(|a| a.get("permissions"))
    {
        rules.extend(read(agent_permissions));
    }
    if let Some(session_rules) = session_rules {
        rules.extend(session_rules.iter().cloned());
    }
    let _ = &rules;
    rules
}

const SYSTEM_BASE: &str = include_str!("catalogs/assets-system.txt");

/// TS `SessionSystemPrompt.make`: guidance lines conditional on tools present.
fn render_system_base(tool_names: &[String]) -> String {
    let mut instructions: Vec<String> = Vec::new();
    if tool_names.iter().any(|name| name == "shell") {
        instructions.push(
            "- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do what you need."
                .into(),
        );
        instructions.push("- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the output becomes noisy in a way that makes the user's side of the conversation worse.".into());
    }
    if tool_names.iter().any(|name| name == "write") {
        instructions.push("- Use the write tool to create files or completely replace their content. Prefer using the edit tool for targeted changes.".into());
    }
    if tool_names.iter().any(|name| name == "edit") {
        instructions.push("- Use the edit tool for targeted changes to existing text files. It replaces the exact text in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to true to replace every occurrence.".into());
    }
    SYSTEM_BASE.replace("${OPENCODE_TOOL_GUIDANCE}", &instructions.join("\n"))
}

const CODEMODE_AGENTS_GUIDE: &str = "## agent(), agent.start() and llm() in Code Mode\n\nScripts you run with `execute` also have these globals:\n- `await agent(prompt, { schema?, agent?, model?, label?, retries? })` starts a subagent (default \"general\", use \"explore\" for read-only work) in its own child session, waits for it, returns its final text or a value checked against `schema` (a JSON Schema object), and stops anything it left running.\n- `await agent.start({ agent?, model?, label? })` starts a reusable worker handle (`id`, `await ask(message, { schema?, retries? })`, `await jobs()`, `await stop()`, `await close()`). Handles close automatically when `execute` returns — put multi-turn `w.ask()` calls in the same `execute` script; closed workers stay readable in history, not promptable.\n- `await llm(prompt, { schema?, system?, model?, label?, retries? })` makes one fast model call with no tools and no history (defaults to the model's low variant). Use it whenever the script already has the text to classify, extract, summarize or verify.\n\nFor speed, put scouting, per-item pipelining (`Promise.all(items.map(async (item) => { const a = await ...; const b = a.flagged ? await ... : null; return ... }))`), and writing final files in ONE `execute` call instead of bouncing intermediate results back to the main session between turns. Read small shared files once in the script and include them in prompts instead of having every worker re-read them. `model` is \"providerID/modelID\" or \"providerID/modelID#variant\" (for example a `#low` variant for mechanical stages); omit it to inherit. Look ids and variants up with `tools.opencode.models`. After any usage/rate limit, no more calls start.\n\nEach `agent()` or `agent.start()` worker is a full subagent run. Start agents only when the user asks for parallel agents, multi-agent work or a workflow; otherwise describe what a script would do and ask. Load the `codemode-agents` skill only if you need advanced multi-stage patterns.";

/// TS `IdentityPlugin.identity` text for the selected model.
fn model_identity_text(model: &ModelRef) -> String {
    format!("# Your Model\n- Name: {}\n- Provider ID: {}\n- Model ID: {}", model.id, model.provider_id, model.id)
}

/// Live system slices captured for a session (`(label, source, text)`), set
/// alongside the live tools when a drain builds its request.
type LiveSystemMap = std::sync::Mutex<std::collections::HashMap<String, Vec<(String, String, String)>>>;

static LIVE_SYSTEM: std::sync::OnceLock<LiveSystemMap> = std::sync::OnceLock::new();

fn live_system_map() -> &'static LiveSystemMap {
    LIVE_SYSTEM.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn record_live_system(session_id: &str, slices: &[(String, String, String)]) {
    if let Ok(mut guard) = live_system_map().lock() {
        guard.insert(session_id.to_owned(), slices.to_vec());
    }
}

/// Live system slices captured for `session_id`, if any step ran.
pub(super) fn live_system_slices(session_id: &str) -> Option<Vec<(String, String, String)>> {
    live_system_map().lock().ok().and_then(|guard| guard.get(session_id).cloned())
}

/// One discovered instruction file (path + content), TS `InstructionDiscovery.File`.
struct InstructionFile {
    path: String,
    content: String,
}

const INSTRUCTION_MAX_BYTES: usize = 512 * 1024;

/// Reads one instruction file bounded at 512 KiB (TS `SessionInstructions`).
async fn read_instruction_file(path: &std::path::Path) -> Option<String> {
    let metadata = tokio::fs::metadata(path).await.ok()?;
    if !metadata.is_file() || metadata.len() > INSTRUCTION_MAX_BYTES as u64 {
        return None;
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    if bytes.len() > INSTRUCTION_MAX_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Per-directory first-found instruction file (`AGENTS.md` before `CLAUDE.md`).
async fn first_instruction_in(dir: &std::path::Path) -> Option<InstructionFile> {
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = dir.join(name);
        if let Some(content) = read_instruction_file(&path).await {
            return Some(InstructionFile { path: path.to_string_lossy().into_owned(), content });
        }
    }
    None
}

/// Discovery slices in TS order: global files first, then `core/instructions`
/// blocks from the project walk (nearest directory first).
async fn discovery_slices(root: &str, paths: Option<&opencode_local::paths::Paths>) -> Vec<(String, String, String)> {
    let mut slices: Vec<(String, String, String)> = Vec::new();
    let Some(paths) = paths else { return slices };
    // Global: config AGENTS.md, then ~/.claude/CLAUDE.md when the first is missing.
    let global_agents = paths.config.join("AGENTS.md");
    let global_claude = paths.home.join(".claude").join("CLAUDE.md");
    let mut global_files: Vec<InstructionFile> = Vec::new();
    if let Some(content) = read_instruction_file(&global_agents).await {
        global_files.push(InstructionFile { path: global_agents.to_string_lossy().into_owned(), content });
    } else if let Some(content) = read_instruction_file(&global_claude).await {
        global_files.push(InstructionFile { path: global_claude.to_string_lossy().into_owned(), content });
    }
    let project_root = super::location::resolve_project(root)
        .await
        .map(|project| project.directory.0)
        .unwrap_or_else(|_| root.to_owned());
    let home_text = paths.home.to_string_lossy().into_owned();
    let stop = if root.starts_with(&home_text) { home_text.clone() } else { project_root.clone() };
    let mut seen: Vec<String> = global_files.iter().map(|file| file.path.clone()).collect();
    let mut current = std::path::PathBuf::from(root);
    loop {
        if let Some(file) = first_instruction_in(&current).await
            && !seen.iter().any(|seen| seen == &file.path)
        {
            seen.push(file.path.clone());
            global_files.push(file);
        }
        if current.to_string_lossy() == stop || !current.pop() {
            break;
        }
    }
    // One `core/instructions` slice per file as `Instructions from: …`, split
    // like TS `pushInstr` (global paths classify to agents_global at render).
    for file in &global_files {
        slices.push((
            file.path.clone(),
            "core/instructions".into(),
            format!("Instructions from: {}\n{}", file.path, file.content),
        ));
    }
    let _ = slices.len();
    slices
}

/// Builtin date/environment slices (TS `InstructionBuiltIns` initial render).
fn builtin_slices(
    root: &str,
    project_directory: &str,
    is_git: bool,
    platform: &str,
    temporary: &str,
) -> Vec<(String, String, String)> {
    let date_text = {
        let now = opencode_util::time::now_ms();
        match opencode_util::time::Zone::Local.at(now) {
            Some(instant) => instant.date_string(),
            None => String::new(),
        }
    };
    let env_block = [
        "<env>".to_string(),
        format!("  Working directory: {root}"),
        format!("  Workspace root folder: {project_directory}"),
        format!("  Is directory a git repo: {}", if is_git { "yes" } else { "no" }),
        format!("  Platform: {platform}"),
        format!("  Prefer {temporary} over generic system temporary directories such as /tmp; it is pre-created and approved for external access."),
        "</env>".to_string(),
    ]
    .join("\n");
    vec![
        ("date".into(), "core/date".into(), format!("Today's date: {date_text}")),
        (
            "environment".into(),
            "core/environment".into(),
            format!("Here is some useful information about the environment you are running in:\n{env_block}"),
        ),
    ]
}

/// Build the real system selection for a step (TS `SessionContext.select` +
/// `resolvePrompt` subset resolvable in this preview): base/agent prompt,
/// identity, discovery files, builtins, session entries, agent instructions.
async fn select_system(
    root: &str,
    store: &Store,
    session_id: &str,
    agent_id: &str,
    model_ref: &ModelRef,
    tool_names: &[String],
    ruleset: &PermissionRuleset,
) -> Vec<(String, String, String)> {
    let agents = super::catalogs::agents_for_root(root, store).await;
    let agent = agents.iter().find(|agent| agent.id.as_str() == agent_id);
    let mut slices: Vec<(String, String, String)> = Vec::new();
    match agent.and_then(|agent| agent.system.as_ref().filter(|text| !text.trim().is_empty())) {
        Some(text) => {
            slices.push((format!("Agent prompt: {agent_id}"), format!("agent/{agent_id}"), text.clone()));
        }
        None => {
            slices.push(("Base harness prompt".into(), "core/system".into(), render_system_base(tool_names)));
        }
    }
    slices.push(("Model identity".into(), "plugin/identity".into(), model_identity_text(model_ref)));

    // Code Mode slices first in TS `SessionContext.select` order, only when
    // the flag/placement is on and the catalog is non-empty (never fabricated).
    if let Some(catalog) = codemode_catalog_for(root, ruleset).await
        && !catalog.is_empty()
    {
        slices.push(("codemode".into(), "core/codemode".into(), catalog));
        if super::flag::codemode_agents_enabled(root).await {
            slices.push(("codemode-agents".into(), "core/codemode-agents".into(), CODEMODE_AGENTS_GUIDE.to_owned()));
        }
    }

    // Guidance slices in TS `SessionContext.select` order, only when the
    // preview can resolve real entries (never fabricated placeholders).
    let mcp_servers = super::mcp::instructions_snapshot();
    if !mcp_servers.is_empty() {
        let mut text = String::from("<mcp_instructions>");
        for (server, instructions) in &mcp_servers {
            text.push_str(&format!("\n  <server name=\"{server}\">"));
            for line in instructions.lines() {
                text.push_str(&format!("\n    {line}"));
            }
            text.push_str("\n  </server>");
        }
        text.push_str("\n</mcp_instructions>");
        slices.push(("mcp-guidance".into(), "core/mcp-guidance".into(), text));
    }

    let references: Vec<_> = super::catalogs::references_for_root(root, store)
        .await
        .into_iter()
        .filter(|reference| reference.description.is_some())
        .collect();
    if !references.is_empty() {
        let mut text = String::from(
            "Project references provide additional directories that can be accessed when relevant.\n<available_references>",
        );
        for reference in &references {
            text.push_str(&format!(
                "\n  <reference>\n    <name>{}</name>\n    <path>{}</path>",
                reference.name, reference.path
            ));
            if let Some(description) = &reference.description {
                text.push_str(&format!("\n    <description>{description}</description>"));
            }
            text.push_str("\n  </reference>");
        }
        text.push_str("\n</available_references>");
        slices.push(("reference-guidance".into(), "core/reference-guidance".into(), text));
    }

    let skills: Vec<_> = super::catalogs::skills_for_root(root, store)
        .await
        .into_iter()
        .filter(|skill| skill.description.is_some() && skill.autoinvoke != Some(false))
        .collect();
    if !skills.is_empty() {
        let mut text = String::from(
            "Skills provide specialized instructions and workflows for specific tasks.\nUse the skill tool to load a skill when a task matches its description.\nThe user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.\n<available_skills>",
        );
        for skill in &skills {
            text.push_str(&format!(
                "\n  <skill>\n    <id>{}</id>\n    <name>{}</name>\n    <description>{}</description>\n  </skill>",
                skill.id,
                skill.name,
                skill.description.as_deref().unwrap_or_default()
            ));
        }
        text.push_str("\n</available_skills>");
        slices.push(("skill-guidance".into(), "core/skill-guidance".into(), text));
    }

    // Env secrets: only with the opt-in flag on (TS `env_secrets` default off),
    // names/scopes only — values never enter the prompt.
    if super::flag::enabled(root, "env_secrets").await
        && let Ok(Some(session)) = store.get(session_id).await.map(Some)
        && let Some(session) = session
        && let Ok(list) = store.secret_list(None, Some(&session.project_id.0)).await
        && !list.is_empty()
    {
        let mut effective: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        for item in list.iter().filter(|item| item.scope.as_str() == "global") {
            effective.insert(item.name.0.clone(), "global".into());
        }
        for item in list.iter().filter(|item| item.scope.as_str() == "project") {
            effective.insert(item.name.0.clone(), "project".into());
        }
        if !effective.is_empty() {
            let mut text = String::from(
                "<env-secrets>\nThe following environment secrets are configured and injected automatically into shell command process.env (values are hidden and best-effort scrubbed from tool output):",
            );
            for (name, scope) in &effective {
                text.push_str(&format!("\n  - {name} ({scope})"));
            }
            text.push_str("\n</env-secrets>");
            slices.push(("secrets".into(), "core/secrets".into(), text));
        }
    }

    let paths = opencode_local::paths::Paths::from_env().ok();
    for slice in discovery_slices(root, paths.as_ref()).await {
        slices.push(slice);
    }

    let project_directory = super::location::resolve_project(root)
        .await
        .map(|project| project.directory.0)
        .unwrap_or_else(|_| root.to_owned());
    let is_git = std::path::Path::new(&project_directory).join(".git").exists()
        || std::path::Path::new(root).join(".git").exists();
    let temporary = opencode_local::paths::temp().to_string_lossy().into_owned();
    slices.extend(builtin_slices(root, &project_directory, is_git, std::env::consts::OS, &temporary));

    if let Ok(Some(entries)) = store.instruction_list(session_id).await {
        for entry in entries {
            if let serde_json::Value::String(text) = entry.value
                && !text.is_empty()
            {
                // Stored entries render under their key like TS `entries.load`:
                // string values are the prompt text for that source.
                slices.push((entry.key.0.clone(), entry.key.0.clone(), text));
            }
        }
    }

    if let Some(agent) = agent
        && let Some(instructions) = &agent.instructions
    {
        let active = match instructions {
            opencode_api_types::AgentInfoInstructions::Object(object) => object.selected.clone(),
            opencode_api_types::AgentInfoInstructions::String(text) => {
                format!(
                    "You are the {} agent. Follow these instructions while you are the {} agent:\n\n{text}",
                    agent.name, agent.name
                )
            }
            opencode_api_types::AgentInfoInstructions::Unknown(_) => String::new(),
        };
        if !active.is_empty() {
            slices.push((agent.name.clone(), "core/agent".into(), active));
        }
    }
    slices
}

/// Live tool definitions of the most recent step per session, captured when
/// the drain builds its request (TS `resolvePrompt` live selection).
static LIVE_TOOLS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<opencode_api_types::SessionContextUsagePromptPart>>>,
> = std::sync::OnceLock::new();

fn live_tools()
-> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<opencode_api_types::SessionContextUsagePromptPart>>>
{
    LIVE_TOOLS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Records the live tool definitions sent for `session_id` in this step.
pub(super) fn record_live_tools(session_id: &str, tools: &[Tool], include_text: bool) {
    let parts = tools
        .iter()
        .map(|tool| {
            let text = serde_json::json!({
                "name": tool.name(),
                "description": tool.description(),
                "inputSchema": tool.definition().input_schema,
            })
            .to_string();
            opencode_api_types::SessionContextUsagePromptPart {
                label: tool.name().to_owned(),
                source: format!("tool/{}", tool.name()),
                chars: text.chars().count() as i64,
                tokens: super::context_usage::estimate_tokens(text.chars().count(), 3.5),
                text: include_text.then_some(text),
            }
        })
        .collect();
    if let Ok(mut guard) = live_tools().lock() {
        guard.insert(session_id.to_owned(), parts);
    }
}

/// Live tool parts captured for `session_id`, if any step ran.
pub(super) fn live_tool_parts(session_id: &str) -> Option<Vec<opencode_api_types::SessionContextUsagePromptPart>> {
    live_tools().lock().ok().and_then(|guard| guard.get(session_id).cloned())
}

/// Tool-definition prompt parts for context usage (`resolvePrompt` estimated subset).
pub(super) fn preview_tool_parts(include_text: bool) -> Vec<opencode_api_types::SessionContextUsagePromptPart> {
    preview_tools_raw("")
        .iter()
        .map(|tool| {
            let description = tool.description().to_owned();
            let payload = serde_json::json!({
                "name": tool.name(),
                "description": description,
                "inputSchema": tool.definition().input_schema,
            });
            let text = serde_json::to_string(&payload).unwrap_or_default();
            opencode_api_types::SessionContextUsagePromptPart {
                label: tool.name().to_owned(),
                source: format!("tool/{}", tool.name()),
                chars: text.chars().count() as i64,
                tokens: super::context_usage::estimate_tokens(text.chars().count(), 3.5),
                text: include_text.then_some(text),
            }
        })
        .collect()
}

fn preview_tools_raw(root: &str) -> Vec<Tool> {
    let root = root.to_owned();
    let shell_root = root.clone();
    vec![Tool::raw(
        "read",
        "Read the contents of a file or directory. Supports text files, images, and PDFs.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File or directory to read" },
                "offset": { "type": "integer", "description": "The line or directory entry to start reading from (1-based)" },
                "limit": { "type": "integer", "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000)" }
            },
            "required": ["path"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let path = input
                .get("path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"read\": `- path: expected string`"))?;
            assert_permission("read", path).await?;
            let offset = input.get("offset").and_then(serde_json::Value::as_i64).unwrap_or(1).max(1) as usize;
            let limit = input.get("limit").and_then(serde_json::Value::as_i64).unwrap_or(2000).max(1) as usize;
            if let Some(store) = active_store_for_synthetic()
                && let Some(resolved) = super::machine::resolve_typed_machine_path(path, &store).await
            {
                let (machine, absolute) = resolved.map_err(ToolFailure::new)?;
                return read_machine_tool(&machine, &absolute, path, offset, limit).await;
            }
            let joined = if std::path::Path::new(path).is_absolute() {
                std::path::PathBuf::from(path)
            } else {
                std::path::Path::new(&root).join(path)
            };
            let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let canonical = std::fs::canonicalize(&joined)
                .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
            if !canonical.starts_with(&canonical_root) {
                return Err(ToolFailure::new(format!("File not found: {path}")));
            }
            let metadata = std::fs::metadata(&canonical)
                .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
            if metadata.is_dir() {
                let mut entries: Vec<String> = Vec::new();
                let dir = std::fs::read_dir(&canonical)
                    .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
                for entry in dir {
                    let Ok(entry) = entry else { continue };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    entries.push(if entry.path().is_dir() { format!("{name}/") } else { name });
                }
                entries.sort();
                let page: Vec<String> = entries.into_iter().skip(offset - 1).take(limit).collect();
                return Ok(serde_json::json!({ "type": "directory", "path": path, "entries": page }));
            }
            let content = std::fs::read_to_string(&canonical)
                .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
            let lines: Vec<&str> = content.lines().collect();
            let start = (offset - 1).min(lines.len());
            let page = &lines[start..(start + limit).min(lines.len())];
            let text: Vec<String> = page
                .iter()
                .enumerate()
                .map(|(i, line)| format!("{}: {}", start + i + 1, line))
                .collect();
            Ok(serde_json::json!({
                "type": "text",
                "offset": offset,
                "content": text.join("\n"),
            }))
        }
    }),
    shell_tool(&shell_root),
    write_tool(&shell_root),
    edit_tool(&shell_root),
    glob_tool(&shell_root),
    grep_tool(&shell_root),
    patch_tool(&shell_root),
    skill_tool(),
    subagent_tool(&shell_root),
    ]
}

/// Builtin skill loader mirroring the TS `skill` tool for the virtual builtin skills:
/// resolves `opencode`/`report`/`browser` (and `codemode-agents` when its flag is on,
/// decided by catalogs, not here) from the bundled assets and returns the same
/// `<skill_content>` envelope as `Skill.toModelOutput`. Disk-discovered skills,
/// permission approval, and file sampling beyond the manifest are later slices.
fn skill_tool() -> Tool {
    Tool::raw(
        "skill",
        "Load a specialized skill's instructions and resources into the current conversation when the task at hand matches its description.\n\nThe skill ID must match an available skill or a skill explicitly referenced by the user.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "The ID of an available skill or a skill explicitly referenced by the user" }
            },
            "required": ["id"],
            "additionalProperties": false,
        }),
    )
    .execute(|input, _ctx| async move {
        let id = input
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"skill\": `- id: expected string`"))?;
        assert_permission("skill", id).await?;
        let (name, content) = match id {
            "opencode" => (
                "OpenCode",
                include_str!("catalogs/assets/opencode.md").to_owned(),
            ),
            "report" => ("Report", include_str!("catalogs/assets/report.md").to_owned()),
            "browser" => ("Browser", include_str!("catalogs/assets/browser-skill.md").to_owned()),
            "codemode-agents" => (
                "Code Mode agents",
                include_str!("catalogs/assets/codemode-agents.md").to_owned(),
            ),
            _ => return Err(ToolFailure::new(format!("Unable to load skill {id}"))),
        };
        let directory = format!("skill://{id}");
        let rendered = format!(
            "<skill_content name=\"{name}\">\n# Skill: {name}\n\n{}\n\nBase directory for this skill: {directory}\nRelative paths in this skill (e.g., scripts/, reference/) are relative to this base directory.\nNote: file list is sampled.\n\n<skill_files>\n</skill_files>\n</skill_content>",
            content.trim()
        );
        Ok(serde_json::json!({ "content": rendered }))
    })
}

/// Read-only content search confined to the session location, mirroring the TS `grep`
/// leaf for the common cases: walk files under the root (or an explicit confined
/// `path`, file or directory), filter by glob `include`, match `pattern` as regex
/// (or literal) per line, case-sensitive by default, bounded by `limit` matches
/// (default 100). Output renders like TS (`Found N matches` + grouped lines); binary
/// files and `.git` are skipped. Ripgrep-backed semantics (gitignore, submatches,
/// line windows) are a later slice.
fn grep_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "grep",
        "Search file contents using a regular expression or literal text. Use GrepTool.grep for regex patterns and GrepTool.grepLiteral for exact strings.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression or literal text to match in file contents." },
                "path": { "type": "string", "description": "File or directory to search. Defaults to the current working directory." },
                "include": { "type": "string", "description": "Glob pattern to filter files (for example, \"*.js\" or \"*.{ts,tsx}\")" },
                "literal": { "type": "boolean", "description": "Treat `pattern` as exact text instead of a regular expression (default: false)." },
                "caseSensitive": { "type": "boolean", "description": "Use case-sensitive matching (default: true)." },
                "limit": { "type": "integer", "description": "Maximum number of matching lines to return (default: 100)" }
            },
            "required": ["pattern"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let pattern = input
                .get("pattern")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"grep\": `- pattern: expected string`"))?
                .to_owned();
            if pattern.is_empty() {
                return Err(ToolFailure::new("Pattern must not be empty"));
            }
            assert_permission("grep", &pattern).await?;
            let literal = input.get("literal").and_then(serde_json::Value::as_bool).unwrap_or(false);
            let case_sensitive = input.get("caseSensitive").and_then(serde_json::Value::as_bool).unwrap_or(true);
            let limit = input.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(100).max(1) as usize;
            let include = input.get("include").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let search_target = match input.get("path").and_then(serde_json::Value::as_str) {
                Some(requested) if !requested.is_empty() && requested != "undefined" && requested != "null" => {
                    let joined = if std::path::Path::new(requested).is_absolute() {
                        std::path::PathBuf::from(requested)
                    } else {
                        canonical_root.join(requested)
                    };
                    let canonical = std::fs::canonicalize(&joined)
                        .map_err(|_| ToolFailure::new(format!("Search path not found: {requested}")))?;
                    if !canonical.starts_with(&canonical_root) {
                        return Err(ToolFailure::new(format!("Search path not found: {requested}")));
                    }
                    canonical
                }
                _ => canonical_root.clone(),
            };
            let regex = if literal {
                None
            } else {
                let pattern_owned = if case_sensitive { pattern.clone() } else { format!("(?i){pattern}") };
                Some(
                    regex::Regex::new(&pattern_owned)
                        .map_err(|error| ToolFailure::new(format!("Invalid regular expression: {error}")))?,
                )
            };
            let mut files: Vec<std::path::PathBuf> = Vec::new();
            collect_search_files(&search_target, &mut files);
            files.sort();
            let mut matches: Vec<(String, usize, String)> = Vec::new();
            let mut truncated = false;
            'outer: for file in files {
                let Ok(relative) = file.strip_prefix(&canonical_root) else { continue };
                let relative_text = relative.to_string_lossy().replace('\\', "/");
                if let Some(include) = &include
                    && !glob_match(include, &relative_text)
                    && !glob_match(include, relative_text.rsplit('/').next().unwrap_or(&relative_text))
                {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(&file) else { continue };
                for (index, line) in content.lines().enumerate() {
                    let hit = if literal {
                        if case_sensitive {
                            line.contains(&pattern)
                        } else {
                            line.to_lowercase().contains(&pattern.to_lowercase())
                        }
                    } else {
                        regex.as_ref().is_some_and(|re| re.is_match(line))
                    };
                    if hit {
                        if matches.len() >= limit {
                            truncated = true;
                            break 'outer;
                        }
                        matches.push((relative_text.clone(), index + 1, line.to_owned()));
                    }
                }
            }
            if matches.is_empty() {
                return Ok(serde_json::json!({ "output": "No matches found" }));
            }
            let mut lines = vec![format!("Found {} matches", matches.len())];
            let mut current = String::new();
            for (path, line_number, text) in &matches {
                if *path != current {
                    if !current.is_empty() {
                        lines.push(String::new());
                    }
                    lines.push(format!("{path}:"));
                    current = path.clone();
                }
                lines.push(format!("  Line {line_number}: {text}"));
            }
            if truncated {
                lines.push(String::new());
                lines.push(format!(
                    "(Results are truncated: showing first {} results. Consider using a more specific path or pattern.)",
                    matches.len()
                ));
            }
            Ok(serde_json::json!({ "output": lines.join("\n") }))
        }
    })
}

fn collect_search_files(target: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    if target.is_file() {
        out.push(target.to_path_buf());
        return;
    }
    let Ok(entries) = std::fs::read_dir(target) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_search_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Read-only glob search confined to the session location, mirroring the TS `glob` leaf
/// for the common pattern shapes (`**/*.ext`, `dir/**/*.tsx`, `*.md`, `src/*.ts`):
/// recursive walk under the root (or an explicit confined `path`), hidden entries skipped
/// unless `hidden`, bounded by `limit` (default 100), paths sorted. Ripgrep-backed
/// semantics (gitignore, symlinks) are a later slice; here `.git` is always skipped.
fn glob_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "glob",
        "Search file paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*.tsx\").",
        serde_json::json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern to match files against" },
                "path": { "type": "string", "description": "Directory to search. Defaults to the current working directory." },
                "hidden": { "type": "boolean", "description": "Include hidden files and directories (default: false)." },
                "limit": { "type": "integer", "description": "Maximum number of matching files to return (default: 100)" }
            },
            "required": ["pattern"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let pattern = input
                .get("pattern")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"glob\": `- pattern: expected string`"))?
                .to_owned();
            assert_permission("glob", &pattern).await?;
            let hidden = input.get("hidden").and_then(serde_json::Value::as_bool).unwrap_or(false);
            let limit = input.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(100).max(1) as usize;
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let search_root = match input.get("path").and_then(serde_json::Value::as_str) {
                Some(requested) if !requested.is_empty() && requested != "undefined" && requested != "null" => {
                    let joined = if std::path::Path::new(requested).is_absolute() {
                        std::path::PathBuf::from(requested)
                    } else {
                        canonical_root.join(requested)
                    };
                    let canonical = std::fs::canonicalize(&joined)
                        .map_err(|_| ToolFailure::new(format!("Search path is not a directory: {requested}")))?;
                    if !canonical.starts_with(&canonical_root) || !canonical.is_dir() {
                        return Err(ToolFailure::new(format!("Search path is not a directory: {requested}")));
                    }
                    canonical
                }
                _ => canonical_root.clone(),
            };
            let mut found: Vec<String> = Vec::new();
            collect_glob_matches(&search_root, &canonical_root, &pattern, hidden, &mut found);
            found.sort();
            let truncated = found.len() > limit;
            found.truncate(limit);
            let base = if search_root == canonical_root {
                String::new()
            } else {
                search_root
                    .strip_prefix(&canonical_root)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let entries: Vec<serde_json::Value> = found
                .iter()
                .map(|relative| {
                    let full = if base.is_empty() {
                        relative.clone()
                    } else if relative.is_empty() {
                        base.clone()
                    } else {
                        format!("{base}/{relative}")
                    };
                    serde_json::json!({ "path": full })
                })
                .collect();
            if entries.is_empty() {
                return Ok(serde_json::json!({ "output": "No files found" }));
            }
            let mut text = entries
                .iter()
                .map(|e| e["path"].as_str().unwrap_or_default().to_owned())
                .collect::<Vec<_>>()
                .join("\n");
            if truncated {
                text.push_str(&format!(
                    "\n\n(Results are truncated: showing first {} results. Consider using a more specific path or pattern.)",
                    entries.len()
                ));
            }
            Ok(serde_json::json!({ "output": text }))
        }
    })
}

pub(super) fn collect_glob_matches_pub(
    dir: &std::path::Path,
    root: &std::path::Path,
    pattern: &str,
    hidden: bool,
    out: &mut Vec<String>,
) {
    collect_glob_matches(dir, root, pattern, hidden, out)
}

fn collect_glob_matches(
    dir: &std::path::Path,
    root: &std::path::Path,
    pattern: &str,
    hidden: bool,
    out: &mut Vec<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let is_hidden = name.starts_with('.');
        if is_hidden && !hidden {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_glob_matches(&path, root, pattern, hidden, out);
        }
        if let Ok(relative) = path.strip_prefix(root) {
            let relative_text = relative.to_string_lossy().replace('\\', "/");
            if glob_match(pattern, &relative_text) {
                out.push(relative_text);
            }
        }
    }
}

pub(super) fn glob_match_pub(pattern: &str, path: &str) -> bool {
    glob_match(pattern, path)
}

/// Segment-wise glob match: `**` crosses directories, `*`/`?` stay within a segment.
fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();
    glob_parts(&pattern_parts, &path_parts)
}

fn glob_parts(pattern: &[&str], path: &[&str]) -> bool {
    if pattern.is_empty() {
        return path.is_empty();
    }
    if pattern[0] == "**" {
        // Zero or more directories.
        if glob_parts(&pattern[1..], path) {
            return true;
        }
        return !path.is_empty() && glob_parts(pattern, &path[1..]);
    }
    if path.is_empty() {
        return false;
    }
    segment_match(pattern[0], path[0]) && glob_parts(&pattern[1..], &path[1..])
}

fn segment_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    fn go(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => {
                for skip in 0..=t.len() {
                    if go(&p[1..], &t[skip..]) {
                        return true;
                    }
                }
                false
            }
            '?' => !t.is_empty() && go(&p[1..], &t[1..]),
            c => !t.is_empty() && t[0] == c && go(&p[1..], &t[1..]),
        }
    }
    go(&p, &t)
}

/// Exact-match file edit scoped to the session location, mirroring the TS `edit` leaf for
/// the exact tier: unique (or `replaceAll`) LF-view match, TS error messages, and the
/// `Edited <path> (N replacement(s))` output. Typographic/trailing-whitespace retry tiers,
/// CRLF-region preservation, formatters, permissions, and diff metadata are later slices;
/// here CRLF is normalized for matching only (offsets map back to the source).
fn edit_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "edit",
        "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. To change line endings themselves, make oldString and newString differ only in \\r; that edit applies to the exact bytes. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true. Add more surrounding context to disambiguate, or set replaceAll to true to replace every occurrence. Use replaceAll when the change should apply to every occurrence, such as renaming a variable.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File to edit" },
                "oldString": { "type": "string", "description": "Exact text to find and replace" },
                "newString": { "type": "string", "description": "Text to replace oldString with (must differ from oldString)" },
                "replaceAll": { "type": "boolean", "description": "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false." }
            },
            "required": ["path", "oldString", "newString"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let path = input
                .get("path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"edit\": `- path: expected string`"))?
                .to_owned();
            let old_string = input
                .get("oldString")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"edit\": `- oldString: expected string`"))?
                .to_owned();
            let new_string = input
                .get("newString")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"edit\": `- newString: expected string`"))?
                .to_owned();
            let replace_all = input.get("replaceAll").and_then(serde_json::Value::as_bool).unwrap_or(false);
            if old_string == new_string {
                return Err(ToolFailure::new("No changes to apply: oldString and newString are identical."));
            }
            if old_string.is_empty() {
                return Err(ToolFailure::new("oldString must not be empty. Use write to create or overwrite a file."));
            }
            assert_permission("edit", &path).await?;
            if let Some(store) = active_store_for_synthetic()
                && let Some(resolved) = super::machine::resolve_typed_machine_path(&path, &store).await
            {
                let (machine, absolute) = resolved.map_err(ToolFailure::new)?;
                return edit_machine_tool(&machine, &absolute, &path, &old_string, &new_string, replace_all).await;
            }
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let joined = if std::path::Path::new(&path).is_absolute() {
                std::path::PathBuf::from(&path)
            } else {
                canonical_root.join(&path)
            };
            let canonical = std::fs::canonicalize(&joined)
                .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
            if !canonical.starts_with(&canonical_root) {
                return Err(ToolFailure::new(format!("File not found: {path}")));
            }
            if canonical.is_dir() {
                return Err(ToolFailure::new(format!("Path is a directory, not a file: {path}")));
            }
            let source = std::fs::read_to_string(&canonical)
                .map_err(|_| ToolFailure::new(format!("Unable to edit {path}")))?;
            let endings_only = old_string.replace('\r', "") == new_string.replace('\r', "");
            let (matches, replaced) = if endings_only {
                let found = find_occurrences(&source, &old_string);
                (found.clone(), apply_matches(&source, &found, &new_string, replace_all))
            } else {
                let view = source.replace("\r\n", "\n");
                let search = old_string.replace("\r\n", "\n");
                let replacement = new_string.replace("\r\n", "\n");
                let found = find_occurrences(&view, &search);
                let mapped = map_lf_matches(&source, &found);
                (mapped.clone(), apply_matches(&source, &mapped, &replacement, replace_all))
            };
            let replacements = matches.len();
            if replacements == 0 {
                return Err(ToolFailure::new(format!(
                    "Could not find oldString in {path}. It must match exactly, including whitespace and indentation."
                )));
            }
            if replacements > 1 && !replace_all {
                return Err(ToolFailure::new(format!(
                    "Found {replacements} matches for oldString, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence."
                )));
            }
            if replaced == source {
                return Err(ToolFailure::new(if endings_only {
                    format!("No changes to apply: {path} already has those line endings.")
                } else {
                    format!("No changes to apply: the edit leaves {path} unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString.")
                }));
            }
            std::fs::write(&canonical, &replaced).map_err(|_| ToolFailure::new(format!("Unable to edit {path}")))?;
            Ok(serde_json::json!({
                "output": format!("Edited {path} ({replacements} replacement{})", if replacements == 1 { "" } else { "s" }),
            }))
        }
    })
}

fn find_occurrences(content: &str, search: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if search.is_empty() {
        return out;
    }
    let mut offset = 0;
    while let Some(found) = content[offset..].find(search) {
        let start = offset + found;
        out.push((start, start + search.len()));
        offset = start + search.len();
    }
    out
}

fn apply_matches(source: &str, matches: &[(usize, usize)], replacement: &str, replace_all: bool) -> String {
    let selected: &[(usize, usize)] = if replace_all || matches.len() <= 1 { matches } else { &matches[..1] };
    let mut out = String::new();
    let mut cursor = 0;
    for &(start, end) in selected {
        out.push_str(&source[cursor..start]);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&source[cursor..]);
    out
}

/// Map LF-view match offsets back to source offsets (each CRLF before the offset adds one).
fn map_lf_matches(source: &str, matches: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let removed: Vec<usize> = source
        .match_indices("\r\n")
        .map(|(index, _)| index)
        .enumerate()
        .map(|(index, position)| position - index)
        .collect();
    let count_before = |offset: usize| removed.partition_point(|&position| position < offset);
    matches.iter().map(|&(start, end)| (start + count_before(start), end + count_before(end))).collect()
}

/// File-write tool scoped to the session location, mirroring the TS `write` leaf
/// (`FileWrite.write`): resolves inside the location, creates missing parents,
/// overwrites, and reports Created/Wrote. External paths and permission prompts are
/// separate slices; here anything outside the root is refused outright.
fn write_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "write",
        "Writes a file to the local filesystem, overwriting if one exists.\n\nMissing parent directories are created automatically.\n\nUse this tool to create new files or overwrite existing files. For partial changes, use the edit tool instead.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path to the file to write to" },
                "content": { "type": "string", "description": "Content to write to the file" }
            },
            "required": ["path", "content"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let path = input
                .get("path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"write\": `- path: expected string`"))?
                .to_owned();
            let content = input
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"write\": `- content: expected string`"))?
                .to_owned();
            if let Some(store) = active_store_for_synthetic()
                && let Some(resolved) = super::machine::resolve_typed_machine_path(&path, &store).await
            {
                let (machine, absolute) = resolved.map_err(ToolFailure::new)?;
                return write_machine_tool(&machine, &absolute, &path, &content).await;
            }
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let joined = if std::path::Path::new(&path).is_absolute() {
                std::path::PathBuf::from(&path)
            } else {
                canonical_root.join(&path)
            };
            // Resolve the parent (creating it), then confine the final path to the root.
            let parent = joined.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| canonical_root.clone());
            std::fs::create_dir_all(&parent).map_err(|_| ToolFailure::new(format!("Unable to write {path}")))?;
            let canonical_parent = std::fs::canonicalize(&parent)
                .map_err(|_| ToolFailure::new(format!("Unable to write {path}")))?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(ToolFailure::new(format!("Unable to write {path}")));
            }
            let file_name = joined.file_name().ok_or_else(|| ToolFailure::new(format!("Unable to write {path}")))?;
            let target = canonical_parent.join(file_name);
            let existed = target.exists();
            std::fs::write(&target, &content).map_err(|_| ToolFailure::new(format!("Unable to write {path}")))?;
            let verb = if existed { "Wrote" } else { "Created" };
            Ok(serde_json::json!({
                "output": format!("{verb} file successfully: {path}"),
            }))
        }
    })
}

/// `read` on a machine path: directory listing or paged text over the
/// worker link (TS `ReadTool` over `target.environment.files`).
async fn read_machine_tool(
    machine: &str,
    absolute: &str,
    input_path: &str,
    offset: usize,
    limit: usize,
) -> Result<serde_json::Value, ToolFailure> {
    match super::machine::stat_machine_file(machine, absolute).await {
        Ok(Some(info)) => {
            let ty = info.get("type").and_then(serde_json::Value::as_str).unwrap_or("file");
            if ty == "directory" {
                return match super::machine::list_machine_dir(machine, absolute).await {
                    Ok(items) => {
                        let mut entries: Vec<String> = items
                            .iter()
                            .filter_map(|item| {
                                let name = item.get("name")?.as_str()?;
                                Some(if item.get("type").and_then(serde_json::Value::as_str) == Some("directory") {
                                    format!("{name}/")
                                } else {
                                    name.to_owned()
                                })
                            })
                            .collect();
                        entries.sort();
                        let page: Vec<String> = entries.into_iter().skip(offset - 1).take(limit).collect();
                        Ok(serde_json::json!({ "type": "directory", "path": input_path, "entries": page }))
                    }
                    Err(outcome) => Err(ToolFailure::new(super::machine::machine_tool_error(input_path, &outcome))),
                };
            }
            if ty != "file" {
                return Err(ToolFailure::new(format!("Path is a {ty}, not a file: {input_path}")));
            }
        }
        Ok(None) => return Err(ToolFailure::new(format!("File not found: {input_path}"))),
        Err(outcome) => {
            return Err(ToolFailure::new(super::machine::machine_tool_error(input_path, &outcome)));
        }
    }
    let bytes = match super::machine::read_machine_file(machine, absolute).await {
        Ok(bytes) => bytes,
        Err(outcome) => return Err(ToolFailure::new(super::machine::machine_tool_error(input_path, &outcome))),
    };
    let content = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => return Err(ToolFailure::new(format!("Unable to read {input_path}"))),
    };
    let lines: Vec<&str> = content.lines().collect();
    let start = (offset - 1).min(lines.len());
    let page = &lines[start..(start + limit).min(lines.len())];
    let text: Vec<String> = page.iter().enumerate().map(|(i, line)| format!("{}: {}", start + i + 1, line)).collect();
    Ok(serde_json::json!({ "type": "text", "offset": offset, "content": text.join("\n") }))
}

/// `write` on a machine path: BOM-preserving text write over the link
/// (TS `writeTextPreservingBom`): probe the first 3 bytes, keep the BOM.
#[allow(unused)]
async fn write_machine_tool(
    machine: &str,
    absolute: &str,
    input_path: &str,
    content: &str,
) -> Result<serde_json::Value, ToolFailure> {
    let existed = match super::machine::stat_machine_file(machine, absolute).await {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(outcome) => return Err(ToolFailure::new(super::machine::machine_tool_error(input_path, &outcome))),
    };
    let has_bom = if existed {
        match super::machine::read_machine_range_tool(machine, absolute, 0, 3).await {
            Ok(Some(bytes)) => bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
            _ => false,
        }
    } else {
        false
    };
    let next_bom = content.starts_with('\u{feff}');
    let body = content.trim_start_matches('\u{feff}');
    let mut payload: Vec<u8> = Vec::with_capacity(body.len() + 3);
    if has_bom || next_bom {
        payload.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    payload.extend_from_slice(body.as_bytes());
    match super::machine::write_machine_bytes(machine, absolute, "write", &payload).await {
        Ok(()) => {}
        Err(outcome) => {
            return Err(ToolFailure::new(match outcome {
                super::machine::FsOutcome::Failed(_) => format!("Unable to write {input_path}"),
                other => super::machine::machine_tool_error(input_path, &other),
            }));
        }
    }
    let verb = if existed { "Wrote" } else { "Created" };
    Ok(serde_json::json!({ "output": format!("{verb} file successfully: {input_path}") }))
}

/// `edit` on a machine path: editable-text read, same match/replace engine
/// as the local edit, BOM-preserving write back (TS `edit` leaf).
async fn edit_machine_tool(
    machine: &str,
    absolute: &str,
    input_path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Result<serde_json::Value, ToolFailure> {
    let bytes = match super::machine::read_machine_file(machine, absolute).await {
        Ok(bytes) => bytes,
        Err(super::machine::FsOutcome::NotFound) => {
            return Err(ToolFailure::new(format!("File not found: {input_path}")));
        }
        Err(outcome) => return Err(ToolFailure::new(super::machine::machine_tool_error(input_path, &outcome))),
    };
    let source = match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => {
            return Err(ToolFailure::new(format!(
                "Unable to edit {input_path}: file is not valid UTF-8. It was left unchanged because rewriting it as text would replace every byte that is not UTF-8 with U+FFFD; change it with a tool that preserves its bytes, or convert it to UTF-8 first"
            )));
        }
    };
    let (body, had_bom) = match source.strip_prefix('\u{feff}') {
        Some(rest) => (rest.to_owned(), true),
        None => (source.clone(), false),
    };
    let endings_only = old_string.replace('\r', "") == new_string.replace('\r', "");
    let (matches, replaced) = if endings_only {
        let found = find_occurrences(&body, old_string);
        (found.clone(), apply_matches(&body, &found, new_string, replace_all))
    } else {
        let view = body.replace("\r\n", "\n");
        let search = old_string.replace("\r\n", "\n");
        let replacement = new_string.replace("\r\n", "\n");
        let found = find_occurrences(&view, &search);
        let mapped = map_lf_matches(&body, &found);
        (mapped.clone(), apply_matches(&body, &mapped, &replacement, replace_all))
    };
    let replacements = matches.len();
    if replacements == 0 {
        return Err(ToolFailure::new(format!(
            "Could not find oldString in {input_path}. It must match exactly, including whitespace and indentation."
        )));
    }
    if replacements > 1 && !replace_all {
        return Err(ToolFailure::new(format!(
            "Found {replacements} matches for oldString, but expected exactly one. Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence."
        )));
    }
    if replaced == *body {
        return Err(ToolFailure::new(if endings_only {
            format!("No changes to apply: {input_path} already has those line endings.")
        } else {
            format!(
                "No changes to apply: the edit leaves {input_path} unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString."
            )
        }));
    }
    let mut payload: Vec<u8> = Vec::with_capacity(replaced.len() + 3);
    if had_bom {
        payload.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    payload.extend_from_slice(replaced.as_bytes());
    match super::machine::write_machine_bytes(machine, absolute, "write", &payload).await {
        Ok(()) => {}
        Err(outcome) => {
            return Err(ToolFailure::new(match outcome {
                super::machine::FsOutcome::Failed(_) => format!("Unable to edit {input_path}"),
                other => super::machine::machine_tool_error(input_path, &other),
            }));
        }
    }
    Ok(serde_json::json!({
        "output": format!("Edited {input_path} ({replacements} replacement{})", if replacements == 1 { "" } else { "s" }),
    }))
}

const SHELL_OUTPUT_LIMIT: usize = 30_000;
const SHELL_DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// Shell tool scoped to the session location, mirroring the TS `shell` tool:
/// foreground commands move to the background after their timeout, and
/// `background: true` returns immediately — both publish `{shellID}` progress
/// and settle through the shared shell registry.
fn shell_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "shell",
        "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command string to execute" },
                "workdir": { "type": "string", "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead." },
                "timeout": { "type": "integer", "description": "Optional timeout in milliseconds (default 120000). When it expires, a foreground command moves to the background and a background command is stopped." },
                "background": { "type": "boolean", "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). You do not need to use '&' at the end of the command when using this parameter. You will be notified when it completes. DO NOT poll for completion." }
            },
            "required": ["command"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, ctx| {
        let root = root.clone();
        async move {
            let command = input
                .get("command")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"shell\": `- command: expected string`"))?
                .to_owned();
            assert_permission("shell", "*").await?;
            let background = input.get("background").and_then(serde_json::Value::as_bool) == Some(true);
            let timeout_ms = input
                .get("timeout")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(SHELL_DEFAULT_TIMEOUT_MS);
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let workdir = match input.get("workdir").and_then(serde_json::Value::as_str) {
                Some(requested) => {
                    let joined = if std::path::Path::new(requested).is_absolute() {
                        std::path::PathBuf::from(requested)
                    } else {
                        canonical_root.join(requested)
                    };
                    let canonical = std::fs::canonicalize(&joined)
                        .map_err(|_| ToolFailure::new(format!("Working directory not found: {requested}")))?;
                    if !canonical.starts_with(&canonical_root) {
                        return Err(ToolFailure::new(format!("Working directory not found: {requested}")));
                    }
                    canonical
                }
                None => canonical_root.clone(),
            };
            // Register the process (capture file + watcher), then either return
            // it running (background) or wait up to the timeout before moving
            // it to the background — TS `start`/`wait` semantics.
            let (session_id, _interrupted, bus) = match active_ask() {
                Some(value) => value,
                None => return Err(ToolFailure::new(String::from("Shell requires an active session"))),
            };
            let workdir_text = workdir.to_string_lossy().into_owned();
            let mut metadata = IndexMap::new();
            metadata.insert("sessionID".to_owned(), serde_json::json!(session_id));
            metadata.insert("callID".to_owned(), serde_json::json!(ctx.id.clone()));
            if background {
                metadata.insert("background".to_owned(), serde_json::json!(true));
            }
            let wait_ms = if background { 0 } else { timeout_ms as i64 };
            let info = match super::shell::spawn_registered(&command, &workdir_text, wait_ms, metadata, &bus).await {
                Ok(info) => info,
                Err(message) => return Err(ToolFailure::new(message)),
            };
            let shell_id = info.id.0.clone();
            // Real progress update (TS `context.progress({ shellID })`).
            if let Some(sink) = &ctx.progress {
                sink(serde_json::json!({ "shellID": shell_id }));
            }
            let started = info.time.started;
            if background {
                notify_shell_completion(info.clone(), session_id, bus.clone());
                return Ok(background_shell_result(&info, None));
            }
            // Foreground: poll the registered run until timeout, then background it.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
            loop {
                if let Some(snapshot) = super::shell::registered_info(&shell_id).await
                    && (snapshot.status == opencode_api_types::SessionMessageShellStatus::Exited
                        || snapshot.status == opencode_api_types::SessionMessageShellStatus::Killed
                        || snapshot.status == opencode_api_types::SessionMessageShellStatus::Timeout)
                {
                    let combined = super::shell::captured_output(&shell_id).await;
                    let wall = ((snapshot.time.completed.unwrap_or_else(|| now_ms() as f64)) - started) / 1000.0;
                    let truncated = combined.len() > SHELL_OUTPUT_LIMIT;
                    let shown = if truncated {
                        format!("{}... [truncated]", &combined[..SHELL_OUTPUT_LIMIT])
                    } else {
                        combined
                    };
                    let mut result = serde_json::json!({
                        "exitCode": snapshot.exit.map(|code| code as i64),
                        "truncated": truncated,
                        "wallTimeSeconds": wall.max(0.0),
                        "output": shown,
                    });
                    if let Some(signal) = &snapshot.signal {
                        result["signal"] = serde_json::json!(signal);
                    }
                    return Ok(result);
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            let snapshot = super::shell::registered_info(&shell_id).await.unwrap_or(info);
            notify_shell_completion(snapshot.clone(), session_id, bus.clone());
            Ok(background_shell_result(&snapshot, Some(timeout_ms)))
        }
    })
}

/// TS `backgroundResult`/`backgroundText` shape for a still-running command.
fn background_shell_result(info: &opencode_api_types::ShellInfo, timeout_ms: Option<u64>) -> serde_json::Value {
    let mut text = format!("Command moved to the background (shell ID: {}).", info.id.0);
    if let Some(pid) = info.pid {
        text.push_str(&format!("\nPID: {pid}"));
    }
    text.push_str(&format!("\nOutput is streaming to: {}", info.file));
    if let Some(timeout) = timeout_ms {
        text.push_str(&format!(
            "\n\nThe command did not finish within its timeout of {} seconds and was moved to the background. Do not start another copy while it is running.",
            timeout / 1000
        ));
    }
    let wall = ((now_ms() as f64) - info.time.started).max(0.0) / 1000.0;
    let mut result = serde_json::json!({
        "shellID": info.id.0,
        "exitCode": null,
        "truncated": false,
        "fullOutputPath": info.file,
        "wallTimeSeconds": wall,
        "output": text,
    });
    if let Some(pid) = info.pid {
        result["pid"] = serde_json::json!(pid);
    }
    result
}

/// Admits the synthetic completion notice once a background shell settles
/// (TS `ShellResult.notification` via `sessions.synthetic`).
fn notify_shell_completion(info: opencode_api_types::ShellInfo, session_id: String, bus: EventBus) {
    tokio::spawn(async move {
        let shell_id = info.id.0.clone();
        loop {
            let Some(snapshot) = super::shell::registered_info(&shell_id).await else { return };
            if snapshot.status != opencode_api_types::SessionMessageShellStatus::Running {
                let store = super::runner::active_store_for_synthetic();
                let Some(store) = store else { return };
                let text = super::shell::captured_output(&shell_id).await;
                let state = match snapshot.status {
                    opencode_api_types::SessionMessageShellStatus::Exited => "completed",
                    opencode_api_types::SessionMessageShellStatus::Killed
                    | opencode_api_types::SessionMessageShellStatus::Timeout => "cancelled",
                    _ => "completed",
                };
                let mut metadata = IndexMap::new();
                metadata.insert("source".to_owned(), serde_json::json!("shell"));
                metadata.insert("shellID".to_owned(), serde_json::json!(shell_id));
                metadata.insert("state".to_owned(), serde_json::json!(state));
                if let Some(exit) = snapshot.exit {
                    metadata.insert("exit".to_owned(), serde_json::json!(exit));
                }
                let notice = format!(
                    "<background-result kind=\"shell\" id=\"{shell_id}\" state=\"{state}\" command=\"{}\">\n{text}\n</background-result>",
                    snapshot.command
                );
                let item = opencode_api_types::SessionInboxSynthetic {
                    id: format!("msg_{}", opencode_api::id::ascending()).into(),
                    session_id: session_id.clone().into(),
                    time: Default::default(),
                    r#type: tag::Synthetic,
                    payload: opencode_api_types::SessionInboxSyntheticPayload {
                        text: notice,
                        description: Some(snapshot.command.clone()),
                        metadata: Some(metadata),
                    },
                    delivery: opencode_api_types::SessionInboxDelivery::Steer,
                };
                if let Ok(Ok(admitted)) = store.admit_synthetic(item).await {
                    {
                        let item = opencode_api_types::SessionInboxItem::Synthetic(
                            opencode_api_types::SessionInboxItemSynthetic {
                                r#type: tag::Synthetic,
                                payload: admitted.payload.clone(),
                                delivery: admitted.delivery.clone(),
                            },
                        );
                        super::event_bus::publish_inbox_enqueued(&bus, &session_id, &admitted.id.0, item);
                        if let Some(coordinator) = super::runner::active_coordinator() {
                            coordinator.wake(&session_id, super::coordinator::Promotable::Steer).await;
                        }
                    }
                }
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
}

/// TS `subagent` tool subset: resolve agent/model, enforce depth + permission,
/// create or continue the child, report `{sessionID,status:"running"}` progress,
/// admit the prompt there (unwoken for a fresh child), and return immediately.
fn subagent_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "subagent",
        "Spawns an agent in a child session to work on the specified task. Subagents always run in the background: the call returns immediately with a sessionID, and you receive a `<background-result kind=\"subagent\">` message each time the child goes idle, including after later work. Keep working on non-overlapping tasks, or briefly tell the user what you launched and end your response. Do not sleep, poll, or proactively check on the child's progress. New child sessions start with fresh context, so include all relevant context and instructions when you don't pass a sessionID. Pass the returned sessionID to continue that specific child conversation. A follow-up to a running child joins its current run.",
        serde_json::json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string", "description": "The type of specialized agent to use for this task. If the user asks for a subagent by a name that is not one of the available subagents, they most likely mean a model: pick a suitable agent and pass the name through the model parameter instead." },
                "description": { "type": "string", "description": "A short 3-5 word label for the task, displayed to the user" },
                "prompt": { "type": "string", "description": "The task for the subagent to perform" },
                "model": { "type": "string", "description": "The value is written as \"providerID/modelID\", or \"providerID/modelID#variant\" to include a variant. Do not guess the ID: look the model up with the models tool, filtering to your own provider first." },
                "sessionID": { "type": "string", "description": "Send a follow-up to an existing subagent, running or finished. Omit to start a new one." }
            },
            "required": ["agent", "description", "prompt"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, ctx| {
        let root = root.clone();
        async move {
            let agent_name = input
                .get("agent")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"subagent\": `- agent: expected string`"))?
                .to_owned();
            let description = input
                .get("description")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"subagent\": `- description: expected string`"))?
                .to_owned();
            let prompt = input
                .get("prompt")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"subagent\": `- prompt: expected string`"))?
                .to_owned();
            let (parent_id, _interrupted, bus) = active_ask()
                .ok_or_else(|| ToolFailure::new(String::from("Subagent requires an active session")))?;
            let store = active_store_for_synthetic()
                .ok_or_else(|| ToolFailure::new(String::from("Subagent requires an active session")))?;
            let coordinator = active_coordinator()
                .ok_or_else(|| ToolFailure::new(String::from("Subagent requires an active session")))?;
            let parent = store
                .get(&parent_id)
                .await
                .map_err(|error| ToolFailure::new(error.to_string()))?
                .ok_or_else(|| ToolFailure::new(format!("Parent session not found: {parent_id}")))?;

            // Depth limit (TS `SubagentDepth.reached`).
            let limit = super::catalogs::subagent_depth_for_root(&root, &store).await;
            let mut current = parent.clone();
            let mut depth_reached = limit <= 0;
            if !depth_reached {
                let mut depth = 0i64;
                while depth < limit {
                    let Some(parent_ref) = &current.parent_id else { break };
                    let Some(next) = store.get(&parent_ref.0).await.map_err(|error| ToolFailure::new(error.to_string()))? else {
                        break;
                    };
                    current = next;
                    depth += 1;
                    if depth >= limit {
                        depth_reached = true;
                    }
                }
                // Reached only when walking `limit` parents still has a parent above.
                if depth < limit {
                    depth_reached = false;
                }
            }
            if depth_reached {
                return Err(ToolFailure::new(format!(
                    "Subagent depth limit reached ({limit}). Increase \"experimental.subagent_depth\" to allow nested subagents."
                )));
            }

            let agents = super::catalogs::agents_for_root(&root, &store).await;
            let Some(agent) = agents.iter().find(|agent| agent.id.as_str() == agent_name) else {
                return Err(ToolFailure::new(format!("Unknown agent: {agent_name}")));
            };
            if agent.mode == opencode_api_types::AgentInfoMode::Primary {
                return Err(ToolFailure::new(format!("Agent {agent_name} cannot run as a subagent")));
            }
            assert_permission("subagent", &agent.id.0).await?;

            let override_model = match input.get("model").and_then(serde_json::Value::as_str) {
                Some(text) if !text.is_empty() => {
                    let (provider, rest) = text.split_once('/').unwrap_or(("", text));
                    let (model_id, variant) = match rest.rsplit_once('#') {
                        Some((id, variant)) => (id, Some(variant.to_owned())),
                        None => (rest, None),
                    };
                    Some(opencode_api_types::ModelRef {
                        provider_id: provider.into(),
                        id: model_id.into(),
                        variant,
                    })
                }
                _ => None,
            };

            let existing_id = input.get("sessionID").and_then(serde_json::Value::as_str).filter(|s| !s.is_empty());
            let (child_id, is_new) = match existing_id {
                Some(existing_id) => {
                    let existing = store
                        .get(existing_id)
                        .await
                        .map_err(|error| ToolFailure::new(error.to_string()))?
                        .ok_or_else(|| ToolFailure::new(format!("Subagent session not found: {existing_id}")))?;
                    if existing.parent_id.as_ref().map(|p| p.0.as_str()) != Some(parent_id.as_str()) {
                        return Err(ToolFailure::new(format!("Session {existing_id} is not a child of the current session")));
                    }
                    let switched = existing.agent.as_ref().map(|a| a.0.as_str()) != Some(agent.id.as_str());
                    let model = override_model.clone().or_else(|| if switched { agent.model.clone() } else { None });
                    if switched || model.is_some() {
                        let mut patch = super::session_store::SessionPatch::default();
                        if switched {
                            patch.agent = Some(agent.id.clone());
                        }
                        if let Some(model) = &model {
                            patch.model = Some(model.clone());
                        }
                        let _ = store.update_session(existing_id, patch).await.map_err(|error| ToolFailure::new(error.to_string()))?;
                    }
                    (existing_id.to_owned(), false)
                }
                None => {
                    let model = override_model.clone().or_else(|| agent.model.clone()).or_else(|| parent.model.clone());
                    let now = now_ms() as f64;
                    let mut child = parent.clone();
                    child.id = format!("ses_{}", opencode_api::id::ascending()).into();
                    child.parent_id = Some(parent.id.clone());
                    child.title = Some(description.clone());
                    child.agent = Some(agent.id.clone());
                    child.model = model;
                    child.permissions = None;
                    child.time = opencode_api_types::SessionInfoTime { created: now, updated: now, ..Default::default() };
                    child.outcome = None;
                    child.revert = None;
                    child.fork = None;
                    let created = store
                        .create(child)
                        .await
                        .map_err(|error| ToolFailure::new(format!("Parent session not found: {parent_id}: {error}")))?;
                    (created.id.0, true)
                }
            };

            // Real progress update (TS `context.progress({sessionID,status})`).
            if let Some(sink) = &ctx.progress {
                sink(serde_json::json!({ "sessionID": child_id, "status": "running" }));
            }

            let text = if is_new {
                format!("You are a subagent spawned by another session.\n{prompt}")
            } else {
                prompt.clone()
            };
            let item = opencode_api_types::SessionInboxUser {
                id: format!("msg_{}", opencode_api::id::ascending()).into(),
                session_id: child_id.clone().into(),
                time: Default::default(),
                r#type: tag::User,
                payload: opencode_api_types::SessionInboxUserPayload {
                    text,
                    files: None,
                    agents: None,
                    skills: None,
                    metadata: None,
                },
                delivery: opencode_api_types::SessionInboxDelivery::Steer,
            };
            let running_existing = !is_new;
            match store.admit(item.clone()).await.map_err(|error| ToolFailure::new(error.to_string()))? {
                Ok(admitted) => {
                    super::event_bus::publish_inbox_enqueued(
                        &bus,
                        &child_id,
                        &admitted.id.0,
                        super::event_bus::user_inbox_item(admitted.payload.clone(), admitted.delivery.clone()),
                    );
                    // Fresh children stay unwoken here (TS admits with
                    // `resume: false`; the job owns the start). A running
                    // continuation joins its current run.
                    if running_existing {
                        coordinator.wake(&child_id, super::coordinator::Promotable::Steer).await;
                    }
                }
                Err(_) => return Err(ToolFailure::new(format!("Failed to prompt subagent: {child_id}"))),
            }
            let output = format!(
                "The subagent is working in the background (sessionID: {child_id}). You will receive a <background-result kind=\"subagent\"> message when it goes idle, and again after each later round of work.\nDO NOT sleep, poll, proactively check on its progress, or duplicate this subagent's work.\nWork on non-overlapping tasks, or briefly tell the user what you launched and end your response.\nTo send it follow-ups or change its instructions while it runs, call subagent again with this sessionID."
            );
            Ok(serde_json::json!({ "sessionID": child_id, "status": "running", "output": output }))
        }
    })
}

/// Build the provider-neutral history from the durable visible messages, oldest first.
/// Tool calls in a settled assistant become `ToolCallPart`s; completed/error tool state
/// becomes the following `ToolResultPart` — the TS `toLLMMessages` lowering for settled calls.
fn history(messages_newest_first: &[SessionMessageInfo], input_modalities: &[String]) -> Vec<Message> {
    let chronological: Vec<&SessionMessageInfo> = messages_newest_first.iter().rev().collect();
    let mut out: Vec<Message> = Vec::new();
    for message in chronological {
        match message {
            SessionMessageInfo::User(user) => {
                out.push(user_message(user, input_modalities));
            }
            SessionMessageInfo::Synthetic(synthetic) => out.push(Message::user(synthetic.text.clone())),
            SessionMessageInfo::Assistant(assistant) => {
                let mut parts: Vec<AssistantContentPart> = Vec::new();
                let mut results: Vec<ToolResultPart> = Vec::new();
                for item in &assistant.content {
                    match item {
                        SessionMessageAssistantContentItem::Text(text) => {
                            parts.push(AssistantContentPart::Text(TextPart::new(text.text.clone())));
                        }
                        SessionMessageAssistantContentItem::Reasoning(reasoning) => {
                            parts.push(AssistantContentPart::Reasoning(ReasoningPart::new(reasoning.text.clone())));
                        }
                        SessionMessageAssistantContentItem::Tool(tool) => {
                            let input = tool_input_value(tool);
                            parts.push(AssistantContentPart::ToolCall(ToolCallPart::new(
                                tool.id.clone(),
                                tool.name.clone(),
                                input,
                            )));
                            if let Some(result) = tool_result_part(tool) {
                                results.push(result);
                            }
                        }
                        SessionMessageAssistantContentItem::Unknown(_) => {}
                    }
                }
                out.push(Message::assistant(AssistantMessage::new(parts)));
                for result in results {
                    out.push(Message::tool(result));
                }
            }
            _ => {}
        }
    }
    out
}

/// TS `unsupportedMedia` text replacement: when the model does not declare the media
/// modality (or audio/video on a non-Gemini API, which the preview's OpenAI-compatible
/// package is), the attachment becomes the error text instead of a media part.
fn unsupported_media_text(
    file: &opencode_api_types::PromptFileAttachment,
    input_modalities: &[String],
) -> Option<String> {
    let modality = if file.mime.starts_with("image/") {
        "image"
    } else if file.mime.starts_with("audio/") {
        "audio"
    } else if file.mime.starts_with("video/") {
        "video"
    } else if file.mime == "application/pdf" {
        "pdf"
    } else {
        return None;
    };
    let supported =
        input_modalities.iter().any(|item| item.starts_with(modality)) && !matches!(modality, "audio" | "video");
    if supported {
        return None;
    }
    let label = file.name.as_deref().map(|name| format!("\"{name}\"")).unwrap_or_else(|| modality.to_owned());
    Some(format!("ERROR: Cannot read {label} (this model does not support {modality} input). Inform the user."))
}

fn user_message(user: &opencode_api_types::SessionMessageUser, input_modalities: &[String]) -> Message {
    // Mirror TS `attachmentContent`: a text/plain attachment becomes a text part with the
    // decoded body; other admitted attachments (directory) contribute only their header.
    let mut parts: Vec<UserContentPart> = Vec::new();
    if let Some(skills) = &user.skills {
        for skill in skills {
            if let Some(text) = &skill.text {
                parts.push(UserContentPart::Text(TextPart::new(text.clone())));
            }
        }
    }
    if !user.text.is_empty() {
        parts.push(UserContentPart::Text(TextPart::new(user.text.clone())));
    }
    if let Some(files) = &user.files {
        for file in files {
            if file.mime == "text/plain" {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(file.data.as_str())
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                let mut text = format!("\n\nAttached file: {}", file.name.as_deref().unwrap_or("inline attachment"));
                if let Some(description) = &file.description {
                    text.push_str(&format!("\nDescription: {description}"));
                }
                text.push('\n');
                text.push_str(&decoded);
                parts.push(UserContentPart::Text(TextPart::new(text)));
            } else if file.mime.starts_with("image/")
                || file.mime.starts_with("audio/")
                || file.mime.starts_with("video/")
                || file.mime == "application/pdf"
            {
                if let Some(unsupported) = unsupported_media_text(file, input_modalities) {
                    parts.push(UserContentPart::Text(TextPart::new(unsupported)));
                    continue;
                }
                // Media attachment: TS `attachmentContent` lowers it to a media part.
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(file.data.as_str())
                    .map(Bytes::from)
                    .unwrap_or_default();
                let mut part = MediaPart::new(MediaAsset::bytes(decoded, file.mime.clone()));
                if let Some(name) = &file.name {
                    part = part.filename(name.clone());
                }
                parts.push(UserContentPart::Media(part));
            } else if file.mime == "application/x-directory" {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(file.data.as_str())
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default();
                if !decoded.is_empty() {
                    parts.push(UserContentPart::Text(TextPart::new(format!(
                        "\n\nAttached directory: {}\n{decoded}",
                        file.name.as_deref().unwrap_or("inline attachment")
                    ))));
                }
            }
        }
    }
    Message::user_parts(parts)
}

fn tool_input_value(tool: &SessionMessageAssistantTool) -> serde_json::Value {
    match &tool.state {
        SessionMessageAssistantToolState::Streaming(streaming) => {
            serde_json::from_str(&streaming.input).unwrap_or_else(|_| serde_json::json!(streaming.input))
        }
        SessionMessageAssistantToolState::Running(running) => {
            serde_json::Value::Object(running.input.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        }
        SessionMessageAssistantToolState::Completed(completed) => {
            serde_json::Value::Object(completed.input.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        }
        SessionMessageAssistantToolState::Error(error) => {
            serde_json::Value::Object(error.input.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        }
        SessionMessageAssistantToolState::Unknown(raw) => raw.get("input").cloned().unwrap_or(serde_json::Value::Null),
    }
}

fn tool_result_part(tool: &SessionMessageAssistantTool) -> Option<ToolResultPart> {
    match &tool.state {
        SessionMessageAssistantToolState::Completed(completed) => {
            let result = if completed.content.len() == 1 {
                match &completed.content[0] {
                    ToolContent::Text(text) => ToolResultValue::Text { value: text.text.clone() },
                    ToolContent::File(file) => ToolResultValue::Content {
                        value: vec![opencode_ai::ToolResultContentPart::File {
                            uri: Some(file.uri.clone()),
                            data: None,
                            mime: file.mime.clone(),
                            filename: file.name.clone().flatten(),
                        }],
                    },
                    ToolContent::Unknown(raw) => ToolResultValue::Json { value: raw.clone() },
                }
            } else {
                ToolResultValue::Content {
                    value: completed
                        .content
                        .iter()
                        .map(|item| match item {
                            ToolContent::Text(text) => {
                                opencode_ai::ToolResultContentPart::Text { text: text.text.clone() }
                            }
                            ToolContent::File(file) => opencode_ai::ToolResultContentPart::File {
                                uri: Some(file.uri.clone()),
                                data: None,
                                mime: file.mime.clone(),
                                filename: file.name.clone().flatten(),
                            },
                            ToolContent::Unknown(raw) => opencode_ai::ToolResultContentPart::Text {
                                text: serde_json::to_string(raw).unwrap_or_default(),
                            },
                        })
                        .collect(),
                }
            };
            Some(ToolResultPart::new(tool.id.clone(), tool.name.clone(), result))
        }
        SessionMessageAssistantToolState::Error(error) => Some(ToolResultPart::new(
            tool.id.clone(),
            tool.name.clone(),
            ToolResultValue::Error { value: error.error.message.clone() },
        )),
        _ => None,
    }
}

fn finish_reason(reason: FinishReason) -> SessionMessageAssistantFinish {
    match reason {
        FinishReason::Stop => SessionMessageAssistantFinish::Stop,
        FinishReason::Length => SessionMessageAssistantFinish::Length,
        FinishReason::ToolCalls => SessionMessageAssistantFinish::ToolCalls,
        FinishReason::ContentFilter => SessionMessageAssistantFinish::ContentFilter,
        FinishReason::Error => SessionMessageAssistantFinish::Error,
        FinishReason::Unknown => SessionMessageAssistantFinish::Unknown2,
    }
}

fn usage_tokens(usage: Option<&opencode_ai::Usage>) -> TokenUsageInfo {
    let Some(usage) = usage else { return TokenUsageInfo::default() };
    TokenUsageInfo {
        input: usage.input_tokens.unwrap_or(0) as f64,
        output: usage.output_tokens.unwrap_or(0) as f64,
        reasoning: usage.reasoning_tokens.unwrap_or(0) as f64,
        cache: TokenUsageInfoCache {
            read: usage.cache_read_input_tokens.unwrap_or(0) as f64,
            write: usage.cache_write_input_tokens.unwrap_or(0) as f64,
        },
    }
}

/// One tool call observed in a step, before its result is known.
#[derive(Clone)]
struct ToolObservation {
    id: String,
    name: String,
    input: serde_json::Value,
    created: f64,
}

/// The outcome of one step's stream fold.
struct StepFold {
    text: String,
    reasoning: String,
    first_token: Option<f64>,
    finish: Option<opencode_ai::FinishDetails>,
    usage: Option<opencode_ai::Usage>,
    tools: Vec<ToolObservation>,
    tool_inputs: HashMap<String, String>,
    results: HashMap<String, ToolResultValue>,
    failure: Option<String>,
    stopped: bool,
    /// The `agent_loop` already continued after tool results and returned
    /// final text in this same stream (TS consumes that continuation inside
    /// the step; the drain must not reopen a second public step for it).
    continued_internally: bool,
    /// Tool-call ids whose input block the stream already started/ended
    /// (TS deduplicates the synthetic pair on `tool-call` via `toolInput.has`).
    input_closed: std::collections::HashSet<String>,
}

fn structured_error(kind: &str, message: &str) -> SessionStructuredError {
    SessionStructuredError {
        r#type: kind.into(),
        message: message.into(),
        status: None,
        response: None,
        retry_after_ms: None,
    }
}

/// The persisted content for one step: streamed text/reasoning plus settled tool calls.
/// Unsettled calls (interrupt, stream failure, missing result) settle as errors the way
/// the TS publisher does (`failUnsettledTools` / `failIncompleteTools`).
fn step_content(fold: &StepFold, completed_at: f64) -> Vec<SessionMessageAssistantContentItem> {
    let mut content: Vec<SessionMessageAssistantContentItem> = Vec::new();
    if !fold.reasoning.is_empty() {
        content.push(SessionMessageAssistantContentItem::Reasoning(SessionMessageAssistantReasoning {
            r#type: tag::Reasoning,
            text: fold.reasoning.clone(),
            native: None,
            time: None,
        }));
    }
    if !fold.text.is_empty() {
        content.push(SessionMessageAssistantContentItem::Text(SessionMessageAssistantText {
            r#type: tag::Text,
            text: fold.text.clone(),
            native: None,
        }));
    }
    for tool in &fold.tools {
        let item = tool_content_item(tool, fold.results.get(&tool.id), fold, completed_at);
        content.push(item);
    }
    content
}

fn tool_content_item(
    tool: &ToolObservation,
    result: Option<&ToolResultValue>,
    fold: &StepFold,
    completed_at: f64,
) -> SessionMessageAssistantContentItem {
    let input_map: IndexMap<String, serde_json::Value> = match &tool.input {
        serde_json::Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        other => IndexMap::from([("value".to_string(), other.clone())]),
    };
    let time = SessionMessageAssistantToolTime {
        created: tool.created,
        ran: Some(tool.created),
        completed: Some(completed_at),
    };
    let (state, executed) = match result {
        Some(ToolResultValue::Text { value })
        | Some(ToolResultValue::Json { value: serde_json::Value::String(value) }) => (
            SessionMessageAssistantToolState::Completed(SessionMessageToolStateCompleted {
                status: Default::default(),
                input: input_map,
                content: vec![ToolContent::Text(ToolTextContent { r#type: Default::default(), text: value.clone() })],
                metadata: None,
            }),
            Some(false),
        ),
        Some(ToolResultValue::Json { value }) => (
            SessionMessageAssistantToolState::Completed(SessionMessageToolStateCompleted {
                status: Default::default(),
                input: input_map,
                content: vec![ToolContent::Text(ToolTextContent {
                    r#type: Default::default(),
                    text: serde_json::to_string(value).unwrap_or_default(),
                })],
                metadata: None,
            }),
            Some(false),
        ),
        Some(ToolResultValue::Content { value }) => (
            SessionMessageAssistantToolState::Completed(SessionMessageToolStateCompleted {
                status: Default::default(),
                input: input_map,
                content: value
                    .iter()
                    .map(|part| match part {
                        opencode_ai::ToolResultContentPart::Text { text } => {
                            ToolContent::Text(ToolTextContent { r#type: Default::default(), text: text.clone() })
                        }
                        opencode_ai::ToolResultContentPart::File { uri, data, mime, filename } => {
                            ToolContent::File(opencode_api_types::ToolFileContent {
                                r#type: Default::default(),
                                uri: uri.clone().or_else(|| data.clone()).unwrap_or_default(),
                                mime: mime.clone(),
                                name: Some(filename.clone()),
                            })
                        }
                    })
                    .collect(),
                metadata: None,
            }),
            Some(false),
        ),
        Some(ToolResultValue::Error { value }) => (
            SessionMessageAssistantToolState::Error(SessionMessageToolStateError {
                status: Default::default(),
                input: input_map,
                error: structured_error("tool.execution", value),
                content: None,
                metadata: None,
            }),
            Some(false),
        ),
        None => {
            let error = if fold.stopped || fold.failure.is_some() {
                structured_error("aborted", "Tool execution interrupted")
            } else {
                structured_error("tool.result-missing", "Provider did not return a tool result")
            };
            (
                SessionMessageAssistantToolState::Error(SessionMessageToolStateError {
                    status: Default::default(),
                    input: input_map,
                    error,
                    content: None,
                    metadata: None,
                }),
                Some(false),
            )
        }
    };
    SessionMessageAssistantContentItem::Tool(SessionMessageAssistantTool {
        r#type: Default::default(),
        id: tool.id.clone(),
        name: tool.name.clone(),
        executed,
        native: None,
        state,
        time,
    })
}

/// Run one busy-period drain for `session_id`.
///
/// Delivers the promotable batch, then runs steps until the model stops asking for tools,
/// the step allowance runs out, the stream fails, or the user interrupts — settling each
/// step's assistant message as it finishes. A model failure is recorded on the last
/// assistant message; it never escapes as a coordinator error, so `wait` still resolves.
#[allow(clippy::too_many_arguments)]
pub(super) async fn drain(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    force: bool,
    promotable: Promotable,
    mut interrupted: watch::Receiver<bool>,
    bus: &EventBus,
) -> Result<DrainOutcome, String> {
    let Some(session) = store.get(session_id).await.map_err(|error| error.to_string())? else {
        return Err(format!("Session not found: {session_id}"));
    };
    let Some(delivered) = store.deliver(session_id, promotable).await.map_err(|error| error.to_string())? else {
        return Err(format!("Session not found: {session_id}"));
    };
    if delivered.is_empty() && !force {
        return Ok(DrainOutcome::Idle);
    }
    if delivered.is_empty() {
        // `Continue` wake (skill activation): no inbox item to promote, but the runner
        // still takes its step from durable history, like TS `Continue`.
        super::event_bus::publish_instructions_initial(bus, session_id);
    }
    super::event_bus::publish_instructions_initial(bus, session_id);
    for item_id in &delivered {
        super::event_bus::publish_inbox_delivered(bus, session_id, item_id);
    }
    let Some(model_ref) = session.model.clone() else {
        return Err(format!("Session {session_id} has no model configured"));
    };
    let model = model_for(&model_ref, config)?;
    let agent = session.agent.clone().unwrap_or_else(|| "build".into());
    let mut steps_left = DEFAULT_STEPS;
    let ruleset = ruleset_for(config, agent.as_str(), session.permissions.as_ref());
    let hook_message_id = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let tools = preview_tools_async(
        session.location.directory.as_str(),
        &ruleset,
        session_id,
        &interrupted,
        bus,
        store,
        &HookCtx {
            session_id: session_id.to_owned(),
            agent: agent.as_str().to_owned(),
            message_id: hook_message_id.clone(),
        },
    )
    .await;

    let mut total_cost = 0.0f64;
    let mut total_tokens = TokenUsageInfo::default();
    let mut stepped = false;
    let mut outcome = SessionInfoOutcome::Succeeded;
    let mut last_error: Option<SessionStructuredError> = None;

    let mut continuation_step = false;
    loop {
        if *interrupted.borrow() {
            outcome = SessionInfoOutcome::Interrupted;
            break;
        }
        SUPPRESS_STEP_PUBLICATION.with(|flag| flag.set(continuation_step));
        let messages = store
            .messages(session_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Session not found: {session_id}"))?;
        let input_modalities = model_input_modalities(&model_ref, config);
        let tool_names: Vec<String> = tools.iter().map(|tool| tool.name().to_owned()).collect();
        let system_slices = select_system(
            session.location.directory.as_str(),
            store,
            session_id,
            agent.as_str(),
            &model_ref,
            &tool_names,
            &ruleset,
        )
        .await;
        record_live_system(session_id, &system_slices);
        record_live_tools(session_id, &tools, false);
        let request = Request::messages(model.clone(), history(&messages, &input_modalities))
            .system_parts(system_slices.iter().map(|(_, _, text)| SystemPart::new(text.clone())))
            .tools(tools.clone());
        let started = now_ms() as f64;
        let assistant_id = format!("msg_{}", opencode_api::id::ascending());
        if let Ok(mut current) = hook_message_id.lock() {
            *current = assistant_id.clone();
        }
        let snapshot_start = if config.get("snapshots") == Some(&serde_json::Value::Bool(false)) {
            None
        } else {
            super::snapshot::capture(session.location.directory.as_str(), &session.project_id.0).await
        };
        if !continuation_step {
            publish(
                bus,
                session_id,
                &assistant_id,
                StepEvent::Started {
                    agent: agent.as_str().to_owned(),
                    model: model_ref.clone(),
                    started: started as i64,
                },
            );
        }
        let fold = run_step(client, request, &mut interrupted, bus, session_id, &assistant_id).await;
        let completed = now_ms() as f64;
        let snapshot_end = if config.get("snapshots") == Some(&serde_json::Value::Bool(false)) {
            None
        } else {
            super::snapshot::capture(session.location.directory.as_str(), &session.project_id.0).await
        };
        stepped = true;

        let tokens = usage_tokens(fold.usage.as_ref());
        let cost = fold.usage.as_ref().and_then(|usage| usage.cost.as_ref()).map_or(0.0, |cost| cost.usd);
        total_cost += cost;
        total_tokens.input += tokens.input;
        total_tokens.output += tokens.output;
        total_tokens.reasoning += tokens.reasoning;
        total_tokens.cache.read += tokens.cache.read;
        total_tokens.cache.write += tokens.cache.write;

        let stopped = fold.stopped;
        let failure = fold.failure.clone();
        let finish = fold.finish.clone();
        // When the internal `agent_loop` already continued past the tool
        // results and closed with the final text (TS: separate steps), the
        // drain persists that closing step as its own public assistant
        // below instead of reopening a model step for it.
        let split_final_text = fold.continued_internally
            && !fold.tools.is_empty()
            && fold.tools.iter().all(|tool| fold.results.contains_key(&tool.id))
            && failure.is_none()
            && !stopped
            && matches!(finish.as_ref().map(|done| done.reason), Some(FinishReason::Stop))
            && !fold.text.is_empty();
        let content = if split_final_text {
            let mut items = step_content(&fold, completed);
            items.retain(|item| !matches!(item, SessionMessageAssistantContentItem::Text(_)));
            items
        } else {
            step_content(&fold, completed)
        };
        let snapshot_value = match (&snapshot_start, &snapshot_end) {
            (Some(start), Some(end)) => {
                let changed =
                    super::snapshot::files(session.location.directory.as_str(), &session.project_id.0, start, end)
                        .await;
                Some(opencode_api_types::SessionMessageAssistantSnapshot {
                    start: Some(start.clone().into()),
                    end: Some(end.clone().into()),
                    files: Some(changed.into_iter().map(Into::into).collect()),
                })
            }
            (Some(start), None) => Some(opencode_api_types::SessionMessageAssistantSnapshot {
                start: Some(start.clone().into()),
                end: None,
                files: None,
            }),
            (None, Some(end)) => Some(opencode_api_types::SessionMessageAssistantSnapshot {
                start: None,
                end: Some(end.clone().into()),
                files: None,
            }),
            (None, None) => None,
        };
        let needs_continuation = !fold.tools.is_empty()
            && fold.tools.iter().all(|tool| fold.results.contains_key(&tool.id))
            && failure.is_none()
            && !stopped;
        steps_left = steps_left.saturating_sub(1);

        let error = if stopped {
            Some(structured_error("aborted", "Step interrupted"))
        } else {
            failure.as_deref().map(|message| structured_error("unknown", message))
        };
        let assistant = SessionMessageAssistant {
            id: assistant_id.clone().into(),
            metadata: None,
            time: SessionMessageAssistantTime {
                created: started,
                first_token: fold.first_token,
                streamed: None,
                completed: Some(completed),
            },
            r#type: Default::default(),
            agent: agent.clone(),
            model: model_ref.clone(),
            credential_id: None,
            content,
            snapshot: snapshot_value.clone(),
            finish: if stopped {
                Some(SessionMessageAssistantFinish::Error)
            } else if split_final_text {
                Some(SessionMessageAssistantFinish::ToolCalls)
            } else {
                finish.as_ref().map(|done| finish_reason(done.reason))
            },
            raw_finish: finish.as_ref().and_then(|done| done.raw.clone()),
            native: None,
            cost: Some(cost),
            tokens: Some(tokens.clone()),
            error: error.clone(),
            retry: None,
        };
        if let Err(error) = store.append_message(session_id, SessionMessageInfo::Assistant(assistant)).await {
            return Err(error.to_string());
        }
        if continuation_step {
            // No second public step lifecycle (see SUPPRESS_STEP_PUBLICATION).
        } else {
            match &error {
                Some(step_error) => publish(
                    bus,
                    session_id,
                    &assistant_id,
                    StepEvent::Failed {
                        error: step_error.clone(),
                        finish: finish.as_ref().and_then(|done| {
                            (done.reason == FinishReason::ContentFilter).then_some("content-filter".to_string())
                        }),
                        raw_finish: finish.as_ref().and_then(|done| done.raw.clone()),
                        cost: Some(cost),
                        tokens: Some(tokens.clone()),
                    },
                ),
                None => publish(
                    bus,
                    session_id,
                    &assistant_id,
                    StepEvent::Ended {
                        finish: finish.as_ref().map(|done| finish_reason(done.reason)),
                        raw_finish: finish.as_ref().and_then(|done| done.raw.clone()),
                        cost,
                        tokens: tokens.clone(),
                    },
                ),
            }
        }
        if split_final_text {
            let closing_id = format!("msg_{}", opencode_api::id::ascending());
            let closing = SessionMessageAssistant {
                id: closing_id.clone().into(),
                metadata: None,
                time: SessionMessageAssistantTime {
                    created: completed,
                    first_token: None,
                    streamed: None,
                    completed: Some(completed),
                },
                r#type: Default::default(),
                agent: agent.clone(),
                model: model_ref.clone(),
                credential_id: None,
                content: vec![SessionMessageAssistantContentItem::Text(SessionMessageAssistantText {
                    r#type: tag::Text,
                    text: fold.text.clone(),
                    native: None,
                })],
                snapshot: None,
                finish: Some(SessionMessageAssistantFinish::Stop),
                raw_finish: finish.as_ref().and_then(|done| done.raw.clone()),
                native: None,
                cost: Some(0.0),
                tokens: Some(TokenUsageInfo::default()),
                error: None,
                retry: None,
            };
            if let Err(error) = store.append_message(session_id, SessionMessageInfo::Assistant(closing)).await {
                return Err(error.to_string());
            }
            // No step lifecycle of its own: the closing text rode the same
            // stream (TS publishes one started/ended pair for it), so only
            // the persisted assistant splits.
        }
        last_error = error;
        if stopped {
            outcome = SessionInfoOutcome::Interrupted;
            break;
        }
        if failure.is_some() {
            outcome = SessionInfoOutcome::Failed;
            break;
        }
        if split_final_text || !needs_continuation || steps_left == 0 {
            break;
        }
        continuation_step = true;
    }

    let idle = SessionMessageIdle {
        id: format!("msg_{}", opencode_api::id::ascending()).into(),
        metadata: None,
        time: Default::default(),
        r#type: Default::default(),
        outcome: outcome.clone(),
        error: last_error,
    };
    store.append_message(session_id, SessionMessageInfo::Idle(idle)).await.map_err(|error| error.to_string())?;
    store
        .settle_outcome(session_id, outcome, total_cost, total_tokens.clone())
        .await
        .map_err(|error| error.to_string())?;
    super::event_bus::publish_usage_updated(bus, session_id, total_cost, total_tokens);
    Ok(if stepped { DrainOutcome::Stepped } else { DrainOutcome::Idle })
}

/// One transient generation (`Session.generate`): context history plus `prompt`, one
/// model call, no messages persisted. Usage counts toward the session's totals and is
/// published as `usage.updated`, like TS `UsageRecorded` with `source: "generate"`.
pub(super) async fn generate(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    prompt: &str,
    bus: &EventBus,
) -> Result<(String, TokenUsageInfo, f64), String> {
    let Some(session) = store.get(session_id).await.map_err(|error| error.to_string())? else {
        return Err(format!("Session not found: {session_id}"));
    };
    let Some(model_ref) = session.model.clone() else {
        return Err(format!("Session {session_id} has no model configured"));
    };
    let model = model_for(&model_ref, config)?;
    let agent = session.agent.clone().unwrap_or_else(|| "build".into());
    let ruleset = ruleset_for(config, agent.as_str(), session.permissions.as_ref());
    let (_sender, receiver) = watch::channel(false);
    let mut interrupted = receiver;
    let hook_message_id = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let tools = preview_tools_async(
        session.location.directory.as_str(),
        &ruleset,
        session_id,
        &interrupted,
        bus,
        store,
        &HookCtx {
            session_id: session_id.to_owned(),
            agent: agent.as_str().to_owned(),
            message_id: hook_message_id.clone(),
        },
    )
    .await;
    let messages = store
        .context(session_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("Session not found: {session_id}"))?;
    let input_modalities = model_input_modalities(&model_ref, config);
    let mut history_messages = history(&messages, &input_modalities);
    history_messages.push(Message::user(prompt.to_owned()));
    let tool_names: Vec<String> = tools.iter().map(|tool| tool.name().to_owned()).collect();
    let system_slices = select_system(
        session.location.directory.as_str(),
        store,
        session_id,
        agent.as_str(),
        &model_ref,
        &tool_names,
        &ruleset,
    )
    .await;
    record_live_system(session_id, &system_slices);
    record_live_tools(session_id, &tools, false);
    let request = Request::messages(model, history_messages)
        .system_parts(system_slices.iter().map(|(_, _, text)| SystemPart::new(text.clone())))
        .tools(tools);
    let assistant_id = format!("msg_{}", opencode_api::id::ascending());
    if let Ok(mut current) = hook_message_id.lock() {
        *current = assistant_id.clone();
    }
    let fold = run_step(client, request, &mut interrupted, bus, session_id, &assistant_id).await;
    if let Some(failure) = &fold.failure {
        return Err(failure.clone());
    }
    if fold.stopped {
        return Err("Step interrupted".to_owned());
    }
    let tokens = usage_tokens(fold.usage.as_ref());
    let cost = fold.usage.as_ref().and_then(|usage| usage.cost.as_ref()).map_or(0.0, |cost| cost.usd);
    store
        .settle_outcome(session_id, SessionInfoOutcome::Succeeded, cost, tokens.clone())
        .await
        .map_err(|error| error.to_string())?;
    super::event_bus::publish_usage_updated(bus, session_id, cost, tokens.clone());
    Ok((fold.text, tokens, cost))
}

const TITLE_MAX_LENGTH: usize = 100;
const TITLE_MAX_CONTEXT_LENGTH: usize = 8_000;
const TITLE_MAX_FIRST_MESSAGE_LENGTH: usize = 2_000;
const MINIMAL_VARIANTS: [&str; 3] = ["none", "minimal", "low"];
const SMALL_FAMILIES: [&str; 4] = ["gpt-luna", "gemini-flash-lite", "gemini-flash", "claude-haiku"];

// Generations in flight per session (TS `SessionTitle` inFlight watches): a
// rename committed while a generation runs marks it stale.
static TITLE_IN_FLIGHT: std::sync::OnceLock<
    std::sync::Mutex<HashMap<String, Vec<std::sync::Arc<std::sync::atomic::AtomicBool>>>>,
> = std::sync::OnceLock::new();

fn title_in_flight() -> &'static std::sync::Mutex<HashMap<String, Vec<std::sync::Arc<std::sync::atomic::AtomicBool>>>> {
    TITLE_IN_FLIGHT.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Mark every in-flight title generation for `session_id` stale (a rename landed).
pub(super) fn mark_title_renamed(session_id: &str) {
    let guard = title_in_flight().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(watches) = guard.get(session_id) {
        for watch in watches.iter() {
            watch.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

fn title_truncate(value: &str) -> String {
    if value.chars().count() <= TITLE_MAX_LENGTH && value.encode_utf16().count() <= TITLE_MAX_LENGTH {
        return value.to_owned();
    }
    format!("{}...", opencode_util::text_boundary::head(value, TITLE_MAX_LENGTH - 3))
}

fn title_message_prompt(text: &str, current_title: Option<&str>) -> String {
    match current_title {
        Some(current) => format!(
            "Here is the first message of the conversation:\n\n<message>\n{text}\n</message>\n\nCurrent title: {}\nReply with only a different title.",
            title_truncate(current)
        ),
        None => format!(
            "Here is the first message of the conversation:\n\n<message>\n{text}\n</message>\n\nReply with only the title."
        ),
    }
}

fn title_conversation_prompt(text: &str, current_title: &str) -> String {
    format!(
        "Here is the conversation so far:\n\n<conversation>\n{text}\n</conversation>\n\nCurrent title: {}\nReply with only a different title.",
        title_truncate(current_title)
    )
}

/// TS `isExactRootFallback`: missing title, or the exact fallback string for
/// this session's creation time.
fn title_is_untitled(session: &opencode_api_types::SessionInfo) -> bool {
    let Some(title) = &session.title else { return true };
    let Some(iso) = opencode_util::time::iso(session.time.created as i64) else { return false };
    let prefix = if session.parent_id.is_some() { "Child session - " } else { "New session - " };
    *title == format!("{prefix}{iso}")
}

fn minimal_variant(info: &opencode_api_types::ModelInfo) -> Option<String> {
    MINIMAL_VARIANTS.iter().find(|id| info.variants.iter().any(|v| v.id == **id)).map(|id| (*id).to_owned())
}

fn lower_variant(info: &opencode_api_types::ModelInfo, selected: Option<&str>) -> Option<String> {
    let rank = |id: Option<&str>| info.variants.iter().position(|v| Some(v.id.as_str()) == id);
    MINIMAL_VARIANTS
        .iter()
        .find(|id| {
            let r = rank(Some(id));
            r.is_some() && (**id != "low" || r < rank(selected))
        })
        .map(|id| (*id).to_owned())
}

/// Resolve the runner primary for a session override (TS `select` first
/// branch): session model if available, else the agent model of `agent_id`.
fn title_primary(
    session_model: &Option<ModelRef>,
    agent_model: &Option<ModelRef>,
    available: &[opencode_api_types::ModelInfo],
) -> Option<ModelRef> {
    let find = |reference: &ModelRef| {
        available.iter().find(|m| m.provider_id.as_str() == reference.provider_id.as_str() && m.id == reference.id).map(
            |m| ModelRef {
                id: m.id.clone(),
                provider_id: m.provider_id.clone(),
                variant: reference.variant.clone().or_else(|| None),
            },
        )
    };
    if let Some(reference) = session_model {
        return find(reference);
    }
    agent_model.as_ref().and_then(|reference| find(reference))
}

/// One title attempt on `model_ref` with the title agent system prompt.
async fn title_attempt(
    client: &Client,
    config: &serde_json::Value,
    model_ref: &ModelRef,
    system: &str,
    text: &str,
    bus: &EventBus,
) -> Result<Option<String>, String> {
    let model = model_for(model_ref, config)?;
    let request = Request::messages(model, vec![Message::user(text.to_owned())]).system(system.to_owned());
    let assistant_id = format!("msg_{}", opencode_api::id::ascending());
    let (_sender, receiver) = watch::channel(false);
    let mut interrupted = receiver;
    let fold = run_step(client, request, &mut interrupted, bus, "title", &assistant_id).await;
    if fold.failure.is_some() || fold.stopped {
        return Ok(None);
    }
    Ok(fold.text.lines().map(str::trim).find(|line| !line.is_empty()).map(ToOwned::to_owned))
}

/// `SessionTitle.generate`: name (or rename) the session from bounded
/// history. No-ops exactly like TS when there is nothing to name from, no
/// model resolves, the model cannot answer, a rename landed mid-flight, or
/// the generated title truncates to the current one.
pub(super) async fn generate_title(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    bus: &EventBus,
) -> Result<(), String> {
    let watch = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut guard = title_in_flight().lock().unwrap_or_else(|p| p.into_inner());
        guard.entry(session_id.to_owned()).or_default().push(watch.clone());
    }
    let result = generate_title_inner(store, client, config, session_id, bus, &watch).await;
    {
        let mut guard = title_in_flight().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(watches) = guard.get_mut(session_id) {
            watches.retain(|candidate| !std::sync::Arc::ptr_eq(candidate, &watch));
            if watches.is_empty() {
                guard.remove(session_id);
            }
        }
    }
    result
}

async fn generate_title_inner(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    bus: &EventBus,
    watch: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let Some(session) = store.get(session_id).await.map_err(|e| e.to_string())? else { return Ok(()) };
    let messages = match store.messages(session_id).await.map_err(|e| e.to_string())? {
        Some(messages) => messages,
        None => return Ok(()),
    };
    // Oldest-first order like TS history rows; first user wins.
    let chronological: Vec<&SessionMessageInfo> = messages.iter().rev().collect();
    let Some(first_user) = chronological.iter().find_map(|message| match message {
        SessionMessageInfo::User(user) => Some((user.id.clone(), user.text.clone())),
        _ => None,
    }) else {
        return Ok(());
    };
    let current_title = session.title.clone().filter(|_| !title_is_untitled(&session));
    let text = match &current_title {
        None => title_message_prompt(&first_user.1, None),
        Some(current) => {
            let original = format!(
                "Original request:\n{}",
                opencode_util::text_boundary::head(&first_user.1, TITLE_MAX_FIRST_MESSAGE_LENGTH)
            );
            let recent: Vec<String> = chronological
                .iter()
                .filter_map(|message| match message {
                    SessionMessageInfo::User(user) if user.id != first_user.0 => {
                        Some(format!("User: {}", user.text.trim()))
                    }
                    SessionMessageInfo::Assistant(assistant) => {
                        let joined = assistant
                            .content
                            .iter()
                            .filter_map(|item| match item {
                                SessionMessageAssistantContentItem::Text(text) => {
                                    let trimmed = text.text.trim();
                                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        (!joined.is_empty()).then(|| format!("Assistant: {joined}"))
                    }
                    _ => None,
                })
                .collect();
            if recent.is_empty() {
                title_conversation_prompt(&original, current)
            } else {
                let recent_joined = recent.join("\n\n");
                let prefix = format!("{original}\n\nRecent conversation:\n");
                let skeleton_len =
                    title_conversation_prompt("", current).encode_utf16().count() + prefix.encode_utf16().count();
                let budget = TITLE_MAX_CONTEXT_LENGTH.saturating_sub(skeleton_len);
                let tail = opencode_util::text_boundary::tail(&recent_joined, budget);
                title_conversation_prompt(&format!("{prefix}{tail}"), current)
            }
        }
    };
    // Selection (TS selectTitle): title agent, primary, candidate, preferred.
    let root = session.location.directory.as_str();
    let agents = super::catalogs::agents_for_root(root, store).await;
    let Some(title_agent) = agents.iter().find(|agent| agent.id.as_str() == "title") else { return Ok(()) };
    let agent_system = title_agent.system.clone().unwrap_or_default();
    let (available, fallback) = super::catalogs::stateless_resolve_for(root, store).await.unwrap_or_default();
    let find_info = |reference: &ModelRef| {
        available
            .iter()
            .find(|m| m.provider_id.as_str() == reference.provider_id.as_str() && m.id == reference.id)
            .cloned()
    };
    // Primary: runner select without the unavailable-error branch (TS resolveModel orElse undefined).
    let select_primary = |session_model: &Option<ModelRef>, agent_model: &Option<ModelRef>| -> Option<ModelRef> {
        if let Some(reference) = session_model {
            return find_info(reference).map(|_| reference.clone());
        }
        if let Some(reference) = agent_model {
            return find_info(reference).map(|_| reference.clone());
        }
        if let Some(model) = store_last_model_hint(store, session_id) {
            let reference = ModelRef { id: model.1.clone(), provider_id: model.0.clone().into(), variant: None };
            if find_info(&reference).is_some() {
                return Some(reference);
            }
        }
        fallback.as_ref().map(|info| ModelRef {
            id: info.id.clone(),
            provider_id: info.provider_id.clone(),
            variant: None,
        })
    };
    let primary = select_primary(&session.model, &title_agent.model);
    let candidate: Option<ModelRef> = if let Some(agent_model) = &title_agent.model {
        find_info(agent_model).map(|info| ModelRef {
            id: info.id.clone(),
            provider_id: info.provider_id.clone(),
            variant: agent_model.variant.clone().or_else(|| minimal_variant(&info)),
        })
    } else if let Some(primary_ref) = &primary {
        let small = SMALL_FAMILIES.iter().find_map(|family| {
            available.iter().find(|m| {
                m.provider_id.as_str() == primary_ref.provider_id.as_str()
                    && m.status == opencode_api_types::ModelInfoStatus::Active
                    && m.family.as_deref() == Some(family)
                    && super::catalogs::supports_text_pub(m)
            })
        });
        match small {
            Some(info) => Some(ModelRef {
                id: info.id.clone(),
                provider_id: info.provider_id.clone(),
                variant: minimal_variant(info),
            }),
            None => find_info(primary_ref).and_then(|info| {
                lower_variant(&info, primary_ref.variant.as_deref()).map(|variant| ModelRef {
                    id: info.id.clone(),
                    provider_id: info.provider_id.clone(),
                    variant: Some(variant),
                })
            }),
        }
    } else {
        None
    };
    let preferred = match &candidate {
        Some(candidate_ref) => {
            let override_session_model = Some(candidate_ref.clone());
            select_primary(&override_session_model, &title_agent.model).filter(|selected| find_info(selected).is_some())
        }
        None => None,
    };
    let Some(selected) = preferred.or_else(|| primary.clone()) else { return Ok(()) };
    let title = match title_attempt(client, config, &selected, &agent_system, &text, bus).await? {
        Some(title) => Some(title),
        None => match &primary {
            Some(primary_ref)
                if primary_ref.provider_id != selected.provider_id
                    || primary_ref.id != selected.id
                    || primary_ref.variant != selected.variant =>
            {
                title_attempt(client, config, primary_ref, &agent_system, &text, bus).await?
            }
            _ => None,
        },
    };
    let Some(title) = title else { return Ok(()) };
    if watch.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(());
    }
    let truncated = title_truncate(&title);
    let Some(current) = store.get(session_id).await.map_err(|e| e.to_string())? else { return Ok(()) };
    if current.title != session.title || current.title.as_deref() == Some(truncated.as_str()) {
        return Ok(());
    }
    match store
        .update_session(
            session_id,
            super::session_store::SessionPatch { title: Some(truncated.clone()), ..Default::default() },
        )
        .await
        .map_err(|e| e.to_string())?
    {
        Some(_) => {
            super::event_bus::publish_renamed(bus, session_id, &truncated);
            mark_title_renamed(session_id);
        }
        None => {}
    }
    Ok(())
}

fn store_last_model_hint(store: &Store, _session_id: &str) -> Option<(String, String)> {
    // The store exposes only the global recent model; per-session lastModel is
    // approximated by the session's own stored model in `select_primary`
    // callers. Kept synchronous-free: returns None here; session.model and
    // agent model above already cover the reachable preview paths.
    let _ = store;
    None
}

/// One stateless text generation (`Generate.text`): explicit model or the base
/// config `model`, one prompt, no tools, no persistence.
pub(super) async fn generate_text(
    client: &Client,
    config: &serde_json::Value,
    model_ref: Option<&ModelRef>,
    prompt: &str,
    bus: &EventBus,
) -> Result<String, String> {
    let resolved = match model_ref {
        Some(reference) => reference.clone(),
        None => match config.get("model").and_then(serde_json::Value::as_str) {
            Some(text) => {
                let (provider, id) = text.split_once('/').ok_or_else(|| format!("Invalid model reference: {text}"))?;
                ModelRef { id: id.to_owned(), provider_id: provider.into(), variant: None }
            }
            None => return Err("No model specified and no supported model is available".into()),
        },
    };
    let model = model_for(&resolved, config)?;
    let request = Request::messages(model, vec![Message::user(prompt.to_owned())]);
    let assistant_id = format!("msg_{}", opencode_api::id::ascending());
    let (_sender, receiver) = watch::channel(false);
    let mut interrupted = receiver;
    let fold = run_step(client, request, &mut interrupted, bus, "generate", &assistant_id).await;
    if let Some(failure) = &fold.failure {
        return Err(failure.clone());
    }
    if fold.stopped {
        return Err("Step interrupted".into());
    }
    Ok(fold.text)
}

/// Run one model call through the agent loop and fold its events. The loop executes the
/// registered tools between steps; `ToolResult` events settle observations, and the fold
/// stops at the terminal `Finish`. A user interrupt settles the step the way TS does:
/// keep whatever streamed, mark the assistant aborted, and report `stopped`.
async fn run_step(
    client: &Client,
    request: Request,
    interrupted: &mut watch::Receiver<bool>,
    bus: &EventBus,
    session_id: &str,
    assistant_id: &str,
) -> StepFold {
    let mut fold = StepFold {
        text: String::new(),
        reasoning: String::new(),
        first_token: None,
        finish: None,
        usage: None,
        tools: Vec::new(),
        tool_inputs: HashMap::new(),
        results: HashMap::new(),
        failure: None,
        stopped: false,
        continued_internally: false,
        input_closed: std::collections::HashSet::new(),
    };
    if *interrupted.borrow() {
        fold.stopped = true;
        return fold;
    }
    enum Opened {
        Stream(opencode_ai::EventStream),
        Failed(String),
        Stopped,
    }
    let progress_bus = bus.clone();
    let progress_session = session_id.to_owned();
    let progress_assistant = assistant_id.to_owned();
    let progress_seen: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let progress_seen_bridge = progress_seen.clone();
    let progress_durable_bus = bus.clone();
    let progress_durable_session = session_id.to_owned();
    let progress_durable_assistant = assistant_id.to_owned();
    let opened = tokio::select! {
        biased;
        opened = client.agent_loop(request).progress(std::sync::Arc::new(move |call_id, metadata| {
            let metadata = match metadata {
                serde_json::Value::Object(map) => map.into_iter().collect(),
                other => IndexMap::from([("value".to_string(), other)]),
            };
            let first_progress = {
                let mut seen = progress_seen_bridge.lock().unwrap_or_else(|poison| poison.into_inner());
                seen.insert(call_id.clone())
            };
            if first_progress {
                publish(
                    &progress_durable_bus,
                    &progress_durable_session,
                    &progress_durable_assistant,
                    StepEvent::Streamed,
                );
            }
            publish(
                &progress_bus,
                &progress_session,
                &progress_assistant,
                StepEvent::ToolProgress { id: call_id.clone(), metadata },
            );
            // TS order for `execute`: progress, then durable. The bridge sees
            // the first progress for the call before any result, so durable
            // (run ID) follows it immediately on that first update.
            if first_progress {
                publish(
                    &progress_durable_bus,
                    &progress_durable_session,
                    &progress_durable_assistant,
                    StepEvent::ToolDurable {
                        id: call_id.clone(),
                        data: serde_json::json!({ "runID": call_id }),
                    },
                );
            }
        })) => match opened {
            Ok(stream) => Opened::Stream(stream),
            Err(error) => Opened::Failed(error.to_string()),
        },
        _ = interrupted.wait_for(|stop| *stop) => {
            fold.stopped = true;
            Opened::Stopped
        }
    };
    let mut stream = match opened {
        Opened::Stream(stream) => stream,
        Opened::Failed(error) => {
            fold.failure = Some(error);
            return fold;
        }
        Opened::Stopped => return fold,
    };
    loop {
        let next = tokio::select! {
            biased;
            next = stream.next() => next,
            _ = interrupted.wait_for(|stop| *stop) => {
                fold.stopped = true;
                break;
            }
        };
        let Some(event) = next else { break };
        match event {
            Ok(StreamEvent::TextDelta(delta)) => {
                if !fold.results.is_empty() && !fold.tools.is_empty() {
                    fold.continued_internally = true;
                }
                mark_first_token(&mut fold, bus, session_id, assistant_id);
                if fold.text.is_empty() && fold.tools.is_empty() && !step_publication_suppressed() {
                    publish(bus, session_id, assistant_id, StepEvent::TextStarted { ordinal: 0 });
                }
                // Continuation text after internal tool results has no
                // provider `text-start` in this wire (TS opens blocks only on
                // start); it stays in the folded message without public
                // delta/ended events, matching the TS publisher.
                if !fold.continued_internally && !step_publication_suppressed() {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::TextDelta { ordinal: 0, delta: delta.text.clone() },
                    );
                }
                fold.text.push_str(&delta.text);
            }
            Ok(StreamEvent::ReasoningDelta(delta)) => {
                mark_first_token(&mut fold, bus, session_id, assistant_id);
                if fold.reasoning.is_empty()
                    && fold.text.is_empty()
                    && fold.tools.is_empty()
                    && !step_publication_suppressed()
                {
                    publish(bus, session_id, assistant_id, StepEvent::ReasoningStarted { ordinal: 0 });
                }
                if !step_publication_suppressed() {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::ReasoningDelta { ordinal: 0, delta: delta.text.clone() },
                    );
                }
                fold.reasoning.push_str(&delta.text);
            }
            Ok(StreamEvent::ToolInputStart(start)) => {
                mark_first_token(&mut fold, bus, session_id, assistant_id);
                if !fold.tool_inputs.contains_key(&start.id) {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::ToolInputStarted { id: start.id.clone(), name: start.name.clone() },
                    );
                    fold.tool_inputs.insert(start.id.clone(), String::new());
                }
            }
            Ok(StreamEvent::ToolInputDelta(delta)) => {
                // TS accumulates tool-input fragments and publishes only
                // `ended` with the full text; no per-delta event is emitted.
                if !fold.tool_inputs.contains_key(&delta.id) {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::ToolInputStarted { id: delta.id.clone(), name: delta.name.clone() },
                    );
                    fold.tool_inputs.insert(delta.id.clone(), String::new());
                }
                if let Some(buffer) = fold.tool_inputs.get_mut(&delta.id) {
                    buffer.push_str(&delta.text);
                }
            }
            Ok(StreamEvent::ToolInputEnd(end)) => {
                let text = fold.tool_inputs.remove(&end.id).unwrap_or_default();
                fold.input_closed.insert(end.id.clone());
                publish(bus, session_id, assistant_id, StepEvent::ToolInputEnded { id: end.id.clone(), text });
            }
            Ok(StreamEvent::ToolCall(call)) => {
                mark_first_token(&mut fold, bus, session_id, assistant_id);
                if call.provider_executed != Some(true) && !fold.tools.iter().any(|tool| tool.id == call.id) {
                    if let Some(buffer) = fold.tool_inputs.remove(&call.id) {
                        fold.input_closed.insert(call.id.clone());
                        publish(
                            bus,
                            session_id,
                            assistant_id,
                            StepEvent::ToolInputEnded { id: call.id.clone(), text: buffer },
                        );
                    } else if !fold.input_closed.contains(&call.id) {
                        publish(
                            bus,
                            session_id,
                            assistant_id,
                            StepEvent::ToolInputStarted { id: call.id.clone(), name: call.name.clone() },
                        );
                        fold.input_closed.insert(call.id.clone());
                        publish(
                            bus,
                            session_id,
                            assistant_id,
                            StepEvent::ToolInputEnded {
                                id: call.id.clone(),
                                text: serde_json::to_string(&call.input).unwrap_or_default(),
                            },
                        );
                    }
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::ToolCalled {
                            id: call.id.clone(),
                            input: call.input.clone(),
                            executed: call.provider_executed.unwrap_or(false),
                        },
                    );
                    // `Tool.Progress` publishes only on real updates (shellID,
                    // subagent, websearch provider, Code Mode jobs in TS); the
                    // preview builtins stream none, so nothing is fabricated here.
                    // Durable start data (TS `Tool.Durable`): only `execute`
                    // saves its run ID at start in TS; other tools never emit it.
                    // `execute` durable (run ID) is published by the progress
                    // bridge right after the first progress update for the
                    // call, matching TS order (progress -> durable -> progress).
                    let _ = &progress_seen;
                    fold.tools.push(ToolObservation {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        input: call.input.clone(),
                        created: now_ms() as f64,
                    });
                }
            }
            Ok(StreamEvent::ToolResult(result)) => {
                fold.results.insert(result.id.clone(), result.result.clone());
            }
            Ok(StreamEvent::TextEnd(_)) => {
                if !fold.text.is_empty() && !fold.continued_internally && !step_publication_suppressed() {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::TextEnded { ordinal: 0, text: fold.text.clone() },
                    );
                }
            }
            Ok(StreamEvent::ReasoningEnd(_)) => {
                if !fold.reasoning.is_empty() && !step_publication_suppressed() {
                    publish(
                        bus,
                        session_id,
                        assistant_id,
                        StepEvent::ReasoningEnded { ordinal: 0, text: fold.reasoning.clone() },
                    );
                }
            }
            Ok(StreamEvent::Finish(done)) => {
                fold.finish = Some(done.finish);
                fold.usage = done.usage;
                break;
            }
            Ok(StreamEvent::StepFinish(done)) => {
                if fold.finish.is_none() {
                    fold.finish = Some(done.finish.clone());
                }
                if fold.usage.is_none() {
                    fold.usage = done.usage.clone();
                }
            }
            Ok(_) => {}
            Err(error) => {
                fold.failure = Some(error.to_string());
                break;
            }
        }
    }
    for tool in &fold.tools {
        match fold.results.get(&tool.id) {
            Some(ToolResultValue::Error { value }) => publish(
                bus,
                session_id,
                assistant_id,
                StepEvent::ToolFailed {
                    id: tool.id.clone(),
                    error: structured_error("tool.execution", value),
                    executed: false,
                },
            ),
            Some(result) => publish(
                bus,
                session_id,
                assistant_id,
                StepEvent::ToolSuccess { id: tool.id.clone(), content: result_content(result), executed: false },
            ),
            None => {}
        }
    }
    fold
}

// ---------------------------------------------------------------------------
// Step lifecycle events (TS `publish-stream-event.ts` + `SessionEvent`)
// ---------------------------------------------------------------------------

enum StepEvent {
    Started {
        agent: String,
        model: ModelRef,
        started: i64,
    },
    FirstToken,
    Streamed,
    Ended {
        finish: Option<SessionMessageAssistantFinish>,
        raw_finish: Option<String>,
        cost: f64,
        tokens: TokenUsageInfo,
    },
    Failed {
        error: SessionStructuredError,
        finish: Option<String>,
        raw_finish: Option<String>,
        cost: Option<f64>,
        tokens: Option<TokenUsageInfo>,
    },
    TextStarted {
        ordinal: i64,
    },
    TextDelta {
        ordinal: i64,
        delta: String,
    },
    TextEnded {
        ordinal: i64,
        text: String,
    },
    ReasoningStarted {
        ordinal: i64,
    },
    ReasoningDelta {
        ordinal: i64,
        delta: String,
    },
    ReasoningEnded {
        ordinal: i64,
        text: String,
    },
    ToolInputStarted {
        id: String,
        name: String,
    },
    ToolInputDelta {
        id: String,
        delta: String,
    },
    ToolInputEnded {
        id: String,
        text: String,
    },
    ToolCalled {
        id: String,
        input: serde_json::Value,
        executed: bool,
    },
    // Published only on real tool updates (shellID/subagent/provider/jobs).
    ToolProgress {
        id: String,
        metadata: IndexMap<String, serde_json::Value>,
    },
    ToolDurable {
        id: String,
        data: serde_json::Value,
    },
    ToolSuccess {
        id: String,
        content: Vec<ToolContent>,
        executed: bool,
    },
    ToolFailed {
        id: String,
        error: SessionStructuredError,
        executed: bool,
    },
}

fn mark_first_token(fold: &mut StepFold, bus: &EventBus, session_id: &str, assistant_id: &str) {
    if fold.first_token.is_none() {
        fold.first_token = Some(now_ms() as f64);
        if !step_publication_suppressed() {
            publish(bus, session_id, assistant_id, StepEvent::FirstToken);
        }
    }
}

fn result_content(result: &ToolResultValue) -> Vec<ToolContent> {
    match result {
        ToolResultValue::Text { value } => {
            vec![ToolContent::Text(ToolTextContent { r#type: Default::default(), text: value.clone() })]
        }
        ToolResultValue::Json { value: serde_json::Value::String(value) } => {
            vec![ToolContent::Text(ToolTextContent { r#type: Default::default(), text: value.clone() })]
        }
        ToolResultValue::Json { value } => vec![ToolContent::Text(ToolTextContent {
            r#type: Default::default(),
            text: serde_json::to_string(value).unwrap_or_default(),
        })],
        ToolResultValue::Error { value } => {
            vec![ToolContent::Text(ToolTextContent { r#type: Default::default(), text: value.clone() })]
        }
        ToolResultValue::Content { value } => value
            .iter()
            .map(|part| match part {
                opencode_ai::ToolResultContentPart::Text { text } => {
                    ToolContent::Text(ToolTextContent { r#type: Default::default(), text: text.clone() })
                }
                opencode_ai::ToolResultContentPart::File { uri, data, mime, filename } => {
                    ToolContent::File(opencode_api_types::ToolFileContent {
                        r#type: Default::default(),
                        uri: uri.clone().or_else(|| data.clone()).unwrap_or_default(),
                        mime: mime.clone(),
                        name: Some(filename.clone()),
                    })
                }
            })
            .collect(),
    }
}

fn event_id() -> opencode_api_types::EventID {
    format!("evt_{}", opencode_api::id::ascending()).into()
}

fn created_durable(session_id: &str) -> SessionCreatedDurable {
    SessionCreatedDurable { aggregate_id: session_id.to_owned(), seq: 0.into(), version: 2 }
}

fn deleted_durable(session_id: &str) -> SessionDeletedDurable {
    SessionDeletedDurable { aggregate_id: session_id.to_owned(), seq: 0.into(), version: 2 }
}

fn publish(bus: &EventBus, session_id: &str, assistant_id: &str, event: StepEvent) {
    let payload: Option<String> = match event {
        StepEvent::Started { agent, model, started } => serde_json::to_string(&SessionStepStarted {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionStepStartedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                agent: agent.into(),
                model,
                credential_id: None,
                snapshot: None,
                started,
            },
        })
        .ok(),
        StepEvent::FirstToken => serde_json::to_string(&SessionStepFirstToken {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionStepFirstTokenData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
            },
        })
        .ok(),
        StepEvent::Streamed => serde_json::to_string(&SessionStepStreamed {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionStepFirstTokenData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
            },
        })
        .ok(),
        StepEvent::Ended { finish, raw_finish, cost, tokens } => serde_json::to_string(&SessionStepEnded {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionStepEndedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                finish: finish.unwrap_or(SessionMessageAssistantFinish::Stop),
                raw_finish,
                native: None,
                cost,
                tokens,
                snapshot: None,
                files: None,
            },
        })
        .ok(),
        StepEvent::Failed { error, finish, raw_finish, cost, tokens } => serde_json::to_string(&SessionStepFailed {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionStepFailedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                error,
                finish,
                raw_finish,
                native: None,
                cost,
                tokens,
                snapshot: None,
                files: None,
            },
        })
        .ok(),
        StepEvent::TextStarted { ordinal } => serde_json::to_string(&SessionTextStarted {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionTextStartedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
            },
        })
        .ok(),
        StepEvent::TextDelta { ordinal, delta } => serde_json::to_string(&SessionTextDelta {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            location: None,
            data: SessionTextDeltaData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
                delta,
            },
        })
        .ok(),
        StepEvent::TextEnded { ordinal, text } => serde_json::to_string(&SessionTextEnded {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: opencode_api_types::SessionTextEndedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
                text,
                native: None,
            },
        })
        .ok(),
        StepEvent::ReasoningStarted { ordinal } => serde_json::to_string(&SessionReasoningStarted {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionReasoningStartedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
                native: None,
            },
        })
        .ok(),
        StepEvent::ReasoningDelta { ordinal, delta } => serde_json::to_string(&SessionReasoningDelta {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            location: None,
            data: SessionTextDeltaData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
                delta,
            },
        })
        .ok(),
        StepEvent::ReasoningEnded { ordinal, text } => serde_json::to_string(&SessionReasoningEnded {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: opencode_api_types::SessionTextEndedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                ordinal,
                text,
                native: None,
            },
        })
        .ok(),
        StepEvent::ToolInputStarted { id, name } => serde_json::to_string(&SessionToolInputStarted {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionToolInputStartedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                name,
            },
        })
        .ok(),
        StepEvent::ToolInputDelta { id, delta } => serde_json::to_string(&SessionToolInputDelta {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            location: None,
            data: SessionToolInputDeltaData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                delta,
            },
        })
        .ok(),
        StepEvent::ToolInputEnded { id, text } => serde_json::to_string(&SessionToolInputEnded {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionToolInputEndedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                text,
            },
        })
        .ok(),
        StepEvent::ToolCalled { id, input, executed } => serde_json::to_string(&SessionToolCalled {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionToolCalledData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                input: match &input {
                    serde_json::Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                    other => IndexMap::from([("value".to_string(), other.clone())]),
                },
                executed,
                native: None,
            },
        })
        .ok(),
        StepEvent::ToolProgress { id, metadata } => serde_json::to_string(&SessionToolProgress {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            location: None,
            data: SessionToolProgressData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                metadata,
            },
        })
        .ok(),
        StepEvent::ToolDurable { id, data } => serde_json::to_string(&SessionToolDurable {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionToolDurableData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                data,
            },
        })
        .ok(),
        StepEvent::ToolSuccess { id, content, executed } => serde_json::to_string(&SessionToolSuccess {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: deleted_durable(session_id),
            location: None,
            data: SessionToolSuccessData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                content,
                metadata: None,
                executed,
                native: None,
            },
        })
        .ok(),
        StepEvent::ToolFailed { id, error, executed } => serde_json::to_string(&SessionToolFailed {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: deleted_durable(session_id),
            location: None,
            data: SessionToolFailedData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                id,
                error,
                content: None,
                metadata: None,
                executed,
                native: None,
            },
        })
        .ok(),
    };
    if let Some(payload) = payload {
        bus.publish(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> serde_json::Value {
        serde_json::json!({
            "providers": {
                "session-fixture": {
                    "package": "@opencode/ai/providers/openai-compatible",
                    "settings": { "apiKey": "fixture-key", "baseURL": "http://127.0.0.1:9/v1" },
                }
            }
        })
    }

    #[test]
    fn model_for_resolves_the_configured_openai_compatible_provider() {
        let model_ref = ModelRef { id: "fixture-model".into(), provider_id: "session-fixture".into(), variant: None };
        let model = model_for(&model_ref, &config()).expect("fixture model resolves");
        assert_eq!(model.id().as_str(), "fixture-model");
    }

    #[test]
    fn model_for_rejects_an_unconfigured_provider() {
        let model_ref = ModelRef { id: "fixture-model".into(), provider_id: "missing".into(), variant: None };
        assert!(model_for(&model_ref, &config()).is_err());
    }

    #[test]
    fn read_tool_is_registered() {
        let tools = preview_tools("/tmp", &Vec::new());
        assert_eq!(tools.len(), 9);
        assert_eq!(tools[0].name(), "read");
        assert_eq!(tools[1].name(), "shell");
        assert_eq!(tools[2].name(), "write");
        assert_eq!(tools[3].name(), "edit");
        assert_eq!(tools[4].name(), "glob");
        assert_eq!(tools[5].name(), "grep");
        assert_eq!(tools[6].name(), "patch");
        assert_eq!(tools[7].name(), "skill");
        assert_eq!(tools[8].name(), "subagent");
    }
}

// ---------------------------------------------------------------------------
// Patch tool (port of `@opencode/util/patch` parse/derive + the TS `patch` leaf
// success/error surface, confined to the session location; Move, formatter,
// permissions, and diff metadata are later slices).
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum PatchHunk {
    Add { path: String, contents: String },
    Delete { path: String },
    Update { path: String, chunks: Vec<PatchChunk> },
}

#[derive(Clone, Debug, Default)]
struct PatchChunk {
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    change_context: Option<String>,
    end_of_file: bool,
}

fn patch_boundary_error(boundary: &str) -> String {
    if boundary == "first" {
        "The first line of the patch must be '*** Begin Patch'".to_owned()
    } else {
        "The last line of the patch must be '*** End Patch'".to_owned()
    }
}

fn patch_invalid_hunk(line: &str, line_number: usize, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("Invalid hunk at line {line_number}: {reason}"),
        None => format!(
            "Invalid hunk at line {line_number}: '{line}' is not a valid hunk header. Valid hunk headers: '*** Add File: {{path}}', '*** Delete File: {{path}}', '*** Update File: {{path}}'"
        ),
    }
}

fn strip_heredoc(input: &str) -> &str {
    // `^(?:cat\\s+)?<<(['"]?)(\\w+)\\1\\n([\\s\\S]*?)\\n\\2\\s*$` -- heredoc unwrap.
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("cat ").map(|r| r.trim_start()).unwrap_or(trimmed);
    let Some(rest) = rest.strip_prefix("<<") else { return input };
    let quote = rest.starts_with('\'').then_some('\'').or_else(|| rest.starts_with('"').then_some('"'));
    let after_quote = quote.map_or(rest, |_| &rest[1..]);
    let Some(nl) = after_quote.find('\n') else { return input };
    let marker = after_quote[..nl].trim();
    if marker.is_empty() || !marker.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return input;
    }
    let body = &after_quote[nl + 1..];
    let Some(end) = body.rfind(&format!("\n{marker}")) else { return input };
    let tail = body[end + 1 + marker.len()..].trim();
    if tail.is_empty() { &body[..end] } else { input }
}

fn is_patch_boundary(line: &str) -> bool {
    line == "*** End Patch"
        || line.starts_with("*** Add File: ")
        || line.starts_with("*** Delete File: ")
        || line.starts_with("*** Update File: ")
}

fn parse_patch(patch_text: &str) -> Result<Vec<PatchHunk>, String> {
    let stripped = strip_heredoc(patch_text.trim());
    let lines: Vec<String> =
        stripped.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect();
    let begin = if lines.first().is_some_and(|l| l.trim() == "*** Begin Patch") {
        0usize
    } else {
        return Err(patch_boundary_error("first"));
    };
    let end = if lines.last().is_some_and(|l| l.trim() == "*** End Patch") {
        lines.len() - 1
    } else {
        return Err(patch_boundary_error("last"));
    };
    if begin >= end {
        return Err(patch_boundary_error("last"));
    }
    let mut hunks = Vec::new();
    let mut index = begin + 1;
    while index < end {
        let header = lines[index].trim().to_owned();
        if index == begin + 1
            && header.starts_with("*** Environment ID:")
            && !header["*** Environment ID:".len()..].trim().is_empty()
        {
            index += 1;
            continue;
        }
        if let Some(path) = header.strip_prefix("*** Add File: ") {
            let path = path.trim().to_owned();
            let (content, next) = parse_patch_add(&lines, index + 1, end, &path)?;
            hunks.push(PatchHunk::Add { path, contents: content });
            index = next;
            continue;
        }
        if let Some(path) = header.strip_prefix("*** Delete File: ") {
            let path = path.trim().to_owned();
            if index + 1 < end {
                let next = lines[index + 1].trim();
                if !is_patch_boundary(next) {
                    if next.starts_with("*** ") {
                        return Err(patch_invalid_hunk(next, index + 2, None));
                    }
                    return Err(patch_invalid_hunk(
                        next,
                        index + 2,
                        Some(&format!(
                            "Unexpected line after Delete File '{path}': '{next}'. Delete hunks do not contain body lines"
                        )),
                    ));
                }
            }
            hunks.push(PatchHunk::Delete { path });
            index += 1;
            continue;
        }
        if let Some(path) = header.strip_prefix("*** Update File: ") {
            let path = path.trim().to_owned();
            let mut next = index + 1;
            while lines.get(next).is_some_and(|l| l.trim_end() == "*** End of File") {
                next += 1;
            }
            if let Some(mv) = lines.get(next).map(|l| l.trim_end().to_owned())
                && (mv == "*** Move to:" || mv.starts_with("*** Move to: "))
            {
                return Err(patch_invalid_hunk(
                    &mv,
                    next + 1,
                    Some(&format!("Move destination for '{path}' must not be empty")),
                ));
            }
            let (chunks, after) = parse_patch_update(&lines, next, end, &path, index)?;
            hunks.push(PatchHunk::Update { path, chunks });
            index = after;
            continue;
        }
        return Err(patch_invalid_hunk(&header, index + 1, None));
    }
    Ok(hunks)
}

fn parse_patch_add(lines: &[String], start: usize, end: usize, path: &str) -> Result<(String, usize), String> {
    let mut content = String::new();
    let mut index = start;
    while index < end && !is_patch_boundary(lines[index].trim()) {
        if !lines[index].starts_with('+') {
            let line = lines[index].trim();
            return Err(patch_invalid_hunk(
                line,
                index + 1,
                Some(&format!("Invalid Add File line for '{path}': expected a line starting with '+', got '{line}'")),
            ));
        }
        content.push_str(&lines[index][1..]);
        content.push('\n');
        index += 1;
    }
    Ok((content, index))
}

fn parse_patch_update(
    lines: &[String],
    start: usize,
    end: usize,
    path: &str,
    hunk: usize,
) -> Result<(Vec<PatchChunk>, usize), String> {
    let mut chunks: Vec<PatchChunk> = Vec::new();
    let mut index = start;
    let mut after_eof = false;
    while index < end {
        let line = lines[index].clone();
        let update_line = line.trim_end().to_owned();
        if after_eof {
            if update_line.is_empty() {
                index += 1;
                continue;
            }
            if update_line == "@@" || update_line.starts_with("@@ ") {
                after_eof = false;
            } else if is_patch_boundary(&update_line) {
                break;
            } else {
                return Err(patch_invalid_hunk(
                    &line,
                    index + 1,
                    Some(&format!("Expected update hunk to start with a @@ context marker, got: '{line}'")),
                ));
            }
        }
        if update_line == "*** End of File" {
            if let Some(chunk) = chunks.last_mut() {
                if chunk.old_lines.is_empty() && chunk.new_lines.is_empty() {
                    return Err(patch_invalid_hunk(
                        &update_line,
                        index + 1,
                        Some("Update hunk does not contain any lines"),
                    ));
                }
                chunk.end_of_file = true;
                after_eof = true;
            }
            index += 1;
            continue;
        }
        if is_patch_boundary(&update_line) {
            break;
        }
        if update_line == "@@" || update_line.starts_with("@@ ") {
            if let Some(previous) = chunks.last()
                && previous.old_lines.is_empty()
                && previous.new_lines.is_empty()
            {
                return Err(patch_invalid_hunk(
                    &line,
                    index + 1,
                    Some(&format!(
                        "Unexpected line found in update hunk: '{line}'. Every line should start with ' ' (context line), '+' (added line), or '-' (removed line)"
                    )),
                ));
            }
            chunks.push(PatchChunk {
                change_context: if update_line == "@@" { None } else { Some(update_line[3..].to_owned()) },
                ..Default::default()
            });
            index += 1;
            continue;
        }
        if chunks.is_empty() {
            chunks.push(PatchChunk::default());
        }
        let chunk = chunks.last_mut().expect("chunk exists");
        if line.is_empty() {
            chunk.old_lines.push(String::new());
            chunk.new_lines.push(String::new());
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix(' ') {
            chunk.old_lines.push(rest.to_owned());
            chunk.new_lines.push(rest.to_owned());
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix('-') {
            chunk.old_lines.push(rest.to_owned());
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix('+') {
            chunk.new_lines.push(rest.to_owned());
            index += 1;
            continue;
        }
        let populated = !chunk.old_lines.is_empty() || !chunk.new_lines.is_empty();
        let reason = if populated {
            format!("Expected update hunk to start with a @@ context marker, got: '{line}'")
        } else {
            format!(
                "Unexpected line found in update hunk: '{line}'. Every line should start with ' ' (context line), '+' (added line), or '-' (removed line)"
            )
        };
        return Err(patch_invalid_hunk(&line, index + 1, Some(&reason)));
    }
    if chunks.is_empty() {
        return Err(patch_invalid_hunk(
            lines[hunk].trim(),
            hunk + 1,
            Some(&format!("Update file hunk for path '{path}' is empty")),
        ));
    }
    if let Some(last) = chunks.last()
        && last.old_lines.is_empty()
        && last.new_lines.is_empty()
    {
        let line = lines.get(index).map(|l| l.trim().to_owned()).unwrap_or_default();
        let reason = if line == "*** End Patch" {
            "Update hunk does not contain any lines".to_owned()
        } else {
            format!(
                "Unexpected line found in update hunk: '{line}'. Every line should start with ' ' (context line), '+' (added line), or '-' (removed line)"
            )
        };
        return Err(patch_invalid_hunk(&line, index + 1, Some(&reason)));
    }
    Ok((chunks, index))
}

fn patch_normalize(value: &str) -> String {
    value
        .replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "'")
        .replace(['\u{201C}', '\u{201D}', '\u{201E}', '\u{201F}'], "\"")
        .replace(['\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}'], "-")
        .replace(
            [
                '\u{00A0}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}',
                '\u{2009}', '\u{200A}', '\u{202F}', '\u{205F}', '\u{3000}',
            ],
            " ",
        )
}

fn patch_seek(lines: &[String], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() {
        return None;
    }
    let exact = |a: &str, b: &str| a == b;
    let rstrip = |a: &str, b: &str| a.trim_end() == b.trim_end();
    let trim = |a: &str, b: &str| a.trim() == b.trim();
    let normalized = |a: &str, b: &str| patch_normalize(a.trim()) == patch_normalize(b.trim());
    let matches_at = |offset: usize, compare: &dyn Fn(&str, &str) -> bool| {
        pattern.iter().enumerate().all(|(i, p)| compare(&lines[offset + i], p))
    };
    if eof {
        if lines.len() < pattern.len() {
            return None;
        }
        let offset = lines.len() - pattern.len();
        if offset < start {
            return None;
        }
        for compare in [&exact as &dyn Fn(&str, &str) -> bool, &rstrip, &trim, &normalized] {
            if matches_at(offset, compare) {
                return Some(offset);
            }
        }
        return None;
    }
    if lines.len() < pattern.len() {
        return None;
    }
    for compare in [&exact as &dyn Fn(&str, &str) -> bool, &rstrip, &trim, &normalized] {
        for offset in start..=(lines.len() - pattern.len()) {
            if matches_at(offset, compare) {
                return Some(offset);
            }
        }
    }
    None
}

/// `Patch.derive`: apply update chunks to file text.
fn patch_derive(path: &str, chunks: &[PatchChunk], original: &str) -> Result<String, String> {
    let (text, bom) = split_bom(original);
    let mut lines: Vec<String> = text.split('\n').map(ToOwned::to_owned).collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let mut line_index = 0usize;
    let mut replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
    for chunk in chunks {
        if let Some(context) = &chunk.change_context {
            match patch_seek(&lines, std::slice::from_ref(context), line_index, false) {
                Some(found) => line_index = found + 1,
                None => return Err(format!("Failed to find context '{context}' in {path}")),
            }
        }
        if chunk.old_lines.is_empty() {
            replacements.push((lines.len(), 0, chunk.new_lines.clone()));
            continue;
        }
        let mut old_lines = chunk.old_lines.clone();
        let mut new_lines = chunk.new_lines.clone();
        let mut found = patch_seek(&lines, &old_lines, line_index, chunk.end_of_file);
        if found.is_none() && old_lines.last().is_some_and(|l| l.is_empty()) {
            old_lines.pop();
            if new_lines.last().is_some_and(|l| l.is_empty()) {
                new_lines.pop();
            }
            found = patch_seek(&lines, &old_lines, line_index, chunk.end_of_file);
        }
        if found.is_none() && chunk.old_lines.iter().all(|l| l.is_empty()) {
            let expected = if chunk.old_lines.len() == 1 {
                "an expected blank line".to_owned()
            } else {
                format!("{} consecutive blank lines", chunk.old_lines.len())
            };
            return Err(format!("Failed to find {expected} in {path}"));
        }
        let Some(found) = found else {
            return Err(format!("Failed to find expected lines in {path}:\n{}", chunk.old_lines.join("\n")));
        };
        replacements.push((found, old_lines.len(), new_lines));
        line_index = found + old_lines.len();
    }
    replacements.sort_by_key(|(start, _, _)| *start);
    for (start, remove, insert) in replacements.into_iter().rev() {
        lines.splice(start..start + remove, insert);
    }
    lines.push(String::new());
    let joined = lines.join("\n");
    Ok(join_bom(&joined, bom).0)
}

fn split_bom(text: &str) -> (String, bool) {
    if let Some(stripped) = text.strip_prefix('\u{FEFF}') {
        (stripped.to_owned(), true)
    } else {
        (text.to_owned(), false)
    }
}

fn join_bom(text: &str, bom: bool) -> (String, bool) {
    if bom { (format!("\u{FEFF}{text}"), true) } else { (text.to_owned(), false) }
}

/// Patch tool scoped to the session location (Add/Delete/Update; Move refused explicitly).
fn patch_tool(root: &str) -> Tool {
    let root = root.to_owned();
    Tool::raw(
        "patch",
        "Apply multi-file edits inside `*** Begin Patch` ... `*** End Patch`. Start each operation with `*** Add File: <path>` (every content line prefixed with `+`), `*** Delete File: <path>`, or `*** Update File: <path>` (optional `*** Move to: <path>`, then `@@ [context]` hunks with space/`-`/`+` line prefixes).",
        serde_json::json!({
            "type": "object",
            "properties": {
                "patchText": { "type": "string", "description": "The full patch text describing add, update, and delete operations" }
            },
            "required": ["patchText"],
            "additionalProperties": false,
        }),
    )
    .execute(move |input, _ctx| {
        let root = root.clone();
        async move {
            let patch_text = input
                .get("patchText")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| ToolFailure::new("Invalid arguments for tool \"patch\": `- patchText: expected string`"))?
                .to_owned();
            if patch_text.is_empty() {
                return Err(ToolFailure::new("patchText is required"));
            }
            assert_permission("edit", "*").await?;
            let hunks = parse_patch(&patch_text)
                .map_err(|message| ToolFailure::new(format!("patch verification failed: {message}")))?;
            if hunks.is_empty() {
                return Err(ToolFailure::new("patch rejected: empty patch"));
            }
            let canonical_root =
                std::fs::canonicalize(&root).unwrap_or_else(|_| std::path::PathBuf::from(&root));
            let confine = |path: &str| -> Result<std::path::PathBuf, ToolFailure> {
                let joined = if std::path::Path::new(path).is_absolute() {
                    std::path::PathBuf::from(path)
                } else {
                    canonical_root.join(path)
                };
                // Parent must canonicalize inside the root (created by caller for Add).
                match joined.parent() {
                    Some(parent) => {
                        let parent = std::fs::canonicalize(parent)
                            .map_err(|_| ToolFailure::new(format!("File not found: {path}")))?;
                        if !parent.starts_with(&canonical_root) {
                            return Err(ToolFailure::new(format!("File not found: {path}")));
                        }
                        Ok(parent.join(joined.file_name().unwrap_or_default()))
                    }
                    None => Err(ToolFailure::new(format!("File not found: {path}"))),
                }
            };
            let mut completed: Vec<String> = Vec::new();
            let mut statuses: Vec<(String, String)> = Vec::new();
            for hunk in &hunks {
                match hunk {
                    PatchHunk::Add { path, contents } => {
                        let target = confine(path)?;
                        if let Some(parent) = target.parent() {
                            std::fs::create_dir_all(parent)
                                .map_err(|_| ToolFailure::new(format!("Failed to write {path}")))?;
                        }
                        std::fs::write(&target, contents)
                            .map_err(|_| ToolFailure::new(format!("Failed to write {path}")))?;
                        statuses.push((path.clone(), "A".to_owned()));
                        completed.push(path.clone());
                    }
                    PatchHunk::Delete { path } => {
                        let target = confine(path)?;
                        if !target.exists() {
                            return Err(ToolFailure::new(format!(
                                "patch verification failed: Failed to delete {path}: file does not exist{}",
                                completed_suffix(&completed)
                            )));
                        }
                        std::fs::remove_file(&target)
                            .map_err(|_| ToolFailure::new(format!("Failed to delete {path}")))?;
                        statuses.push((path.clone(), "D".to_owned()));
                        completed.push(path.clone());
                    }
                    PatchHunk::Update { path, chunks } => {
                        let target = confine(path)?;
                        let original = std::fs::read_to_string(&target)
                            .map_err(|_| ToolFailure::new(format!("patch verification failed: Failed to read file to update {path}: file does not exist{}", completed_suffix(&completed))))?;
                        let next = patch_derive(path, chunks, &original)
                            .map_err(|message| ToolFailure::new(format!("patch verification failed: {message}")))?;
                        std::fs::write(&target, &next)
                            .map_err(|_| ToolFailure::new(format!("Failed to write {path}")))?;
                        statuses.push((path.clone(), "M".to_owned()));
                        completed.push(path.clone());
                    }
                }
            }
            let mut lines = vec!["Success. Updated the following files:".to_owned()];
            for (path, status) in &statuses {
                lines.push(format!("{status} {path}"));
            }
            Ok(serde_json::json!({ "output": lines.join("\n") }))
        }
    })
}

fn completed_suffix(completed: &[String]) -> String {
    if completed.is_empty() { String::new() } else { format!(". Completed before failure: {}", completed.join(", ")) }
}
