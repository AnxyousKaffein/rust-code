//! Location catalogs: agents, commands, skills, references, providers, and models.
//!
//! Ports the read side of the TS catalog services for the sources the preview implements:
//! builtin agents/commands/skills, effective-config overlays (global permissions, per-agent
//! and per-provider/model values, commands, references), markdown discovery under config
//! directory entries and compatibility roots, the `files` reference, the bundled
//! models.dev `opencode` provider catalog, and local provider discovery (ollama/lmstudio/
//! vllm over their HTTP APIs). Live reload, integration/wellknown documents,
//! MCP prompts, remote skill sources, session-derived default-model fallback, and the rest
//! of the models.dev catalog are not faked here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hyper::StatusCode;
use hyper::body::Bytes;
use indexmap::IndexMap;
use opencode_api_types::{
    AgentInfo, AgentInfoInstructions, AgentInfoInstructionsObject, AgentInfoMode, AgentListOutput, AgentNotFoundError,
    CommandInfo, CommandListOutput, ConfigEntry, ConfigEntryDocumentInfo, ConfigEntryDocumentInfoModel,
    ConfigEntryDocumentInfoProvidersValueModelsValueCost, ConfigModelReasoning, InvalidRequestError, ModelCapabilities,
    ModelCost, ModelCostCache, ModelDefaultOutput, ModelInfo, ModelInfoLimit, ModelInfoStatus, ModelInfoTime,
    ModelListOutput, ModelRef, ModelVariant, ModelVariantSettings, PermissionEffect, PermissionRule, PermissionRuleset,
    ProviderCompatibility, ProviderInfo, ProviderInfoActivation, ProviderListOutput, ProviderNotFoundError,
    ProviderRequest, ProviderSettings, ReferenceGitSource, ReferenceInfo, ReferenceListOutput, ReferenceLocalSource,
    ReferenceSource, SkillInfo, TaggedError, tag,
};
use opencode_local::paths::Paths;
use opencode_util::error;
use opencode_util::path::Flavor;

use super::location;
use super::session_store::Store;
use super::{json, unexpected};

mod aisdk_native;
mod models_dev;
mod provider_packages;
mod variant;

pub(super) mod catalog_local;

const PROMPT_EXPLORE: &str = include_str!("catalogs/assets-explore.txt");
const PROMPT_TITLE: &str = include_str!("catalogs/assets-title.txt");
const PROMPT_SUMMARY: &str = include_str!("catalogs/assets-summary.txt");
const OPENCODE_SKILL: &str = include_str!("catalogs/assets/opencode.md");
const OPENCODE_API_SKILL: &str = include_str!("catalogs/assets/opencode-api.md");
const REPORT_SKILL: &str = include_str!("catalogs/assets/report.md");
const CODEMODE_SKILL: &str = include_str!("catalogs/assets/codemode-agents.md");
const BROWSER_SKILL: &str = include_str!("catalogs/assets/browser-skill.md");

const OPENCODE_DESCRIPTION: &str = "Use this skill for any question about OpenCode itself, including how OpenCode works, using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the CLI, TUI, desktop app, and web app.";
const REPORT_DESCRIPTION: &str = "Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, add user-specific reproduction context, and publish the issue with GitHub CLI.";
const CODEMODE_DESCRIPTION: &str = "Read before writing a Code Mode script that calls agent(), agent.start() or llm(): the full API, schemas, and patterns for fanning work out, verifying it and combining the results.";
const BROWSER_DESCRIPTION: &str = "Use the in-app browser: open and read pages, click and fill forms, take screenshots, check console and network logs, and profile performance and memory. Load it before your first browser tool call.";

// ---------------------------------------------------------------------------
// Route handlers
// ---------------------------------------------------------------------------

pub(super) async fn agent_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "agent lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let agents = agents_for(&input).await;
    json(StatusCode::OK, AgentListOutput { location: location_ref, data: agents })
}

/// Effective agents for a location root (subagent tool resolution).
pub(super) async fn agents_for_root(root: &str, store: &Store) -> Vec<AgentInfo> {
    match input_for(None, Some(root), store, "agent lookup").await {
        Ok((_, input)) => agents_for(&input).await,
        Err(_) => Vec::new(),
    }
}

/// Effective skills for a location root (system guidance selection).
pub(super) async fn skills_for_root(root: &str, store: &Store) -> Vec<SkillInfo> {
    match input_for(None, Some(root), store, "skill lookup").await {
        Ok((_, input)) => skills_for(&input).await,
        Err(_) => Vec::new(),
    }
}

/// Effective commands for a location root (plugin host `command.list`).
pub(super) async fn commands_for_root(root: &str, store: &Store) -> Vec<CommandInfo> {
    match input_for(None, Some(root), store, "command lookup").await {
        Ok((_, input)) => commands_for(&input).await,
        Err(_) => Vec::new(),
    }
}

/// Effective commands over already-activated local plugins only: used by
/// catalog notifications so projecting a command change never triggers a
/// nested activation batch (TS `State.get()` read).
pub(super) async fn commands_for_root_cached(root: &str, store: &Store) -> Vec<CommandInfo> {
    match input_for(None, Some(root), store, "command lookup").await {
        Ok((_, input)) => {
            let loaded = super::plugin::loaded_locals_cached(&input.root).await;
            commands_for_loaded(&input, loaded).await
        }
        Err(_) => Vec::new(),
    }
}

/// Effective references for a location root (system guidance selection).
pub(super) async fn references_for_root(root: &str, store: &Store) -> Vec<ReferenceInfo> {
    match input_for(None, Some(root), store, "reference lookup").await {
        Ok((_, input)) => references_for(&input),
        Err(_) => Vec::new(),
    }
}

/// Latest `experimental.subagent_depth` for a root (TS `SubagentDepth`).
pub(super) async fn subagent_depth_for_root(root: &str, store: &Store) -> i64 {
    match input_for(None, Some(root), store, "agent lookup").await {
        Ok((_, input)) => {
            latest(&input.entries, |info| info.experimental.as_ref().and_then(|e| e.subagent_depth)).unwrap_or(1)
        }
        Err(_) => 1,
    }
}

pub(super) async fn agent_get(
    agent_id: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "agent lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let agents = agents_for(&input).await;
    match agents.into_iter().find(|agent| agent.id.as_str() == agent_id) {
        Some(agent) => json(StatusCode::OK, opencode_api_types::AgentGetOutput { location: location_ref, data: agent }),
        None => json(
            StatusCode::NOT_FOUND,
            AgentNotFoundError {
                tag: AgentNotFoundError::TAG.into(),
                agent_id: agent_id.to_owned(),
                message: format!("Agent not found: {agent_id}"),
            },
        ),
    }
}

pub(super) async fn command_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "command lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let commands = commands_for(&input).await;
    json(StatusCode::OK, CommandListOutput { location: location_ref, data: commands })
}

pub(super) async fn skill_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "skill lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let skills = skills_for(&input).await;
    json(StatusCode::OK, opencode_api_types::SkillListOutput { location: location_ref, data: skills })
}

/// `GET /api/experimental/skill/:skillID/file/*`: one file of a skill. `SKILL.md`
/// returns the body without frontmatter; other files read from the skill dir.
pub(super) async fn skill_file(
    skill_id: &str,
    raw_file: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let decoded = percent_decode_skill_path(raw_file);
    let file_not_found = |path: &str| {
        json(
            StatusCode::NOT_FOUND,
            opencode_api_types::FileNotFoundError {
                tag: opencode_api_types::FileNotFoundError::TAG.into(),
                path: path.to_owned(),
                message: format!("File not found: {path}"),
            },
        )
    };
    if !is_safe_relative_path(&decoded) {
        return file_not_found(&decoded);
    }
    let (location_ref, input) = match input_for(query, directory_header, store, "skill file lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    // MCP skills: `<server>:<name>` (listed) or `<server>:<SKILL.md uri>` (confirmed
    // via `skills/get`, TS `McpSkillPlugin` resolve); files read verified on demand.
    if let Some(found) = super::mcp::resolve_skill(skill_id).await {
        let (server, entry) = found;
        return match super::mcp::read_skill_file(&server, &entry, Some(&decoded)).await {
            Ok(file) => {
                let text = file.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                if decoded == "SKILL.md" {
                    let body = split_frontmatter(&text).map(|(_, body)| body.to_owned()).unwrap_or(text);
                    Ok((StatusCode::OK, Bytes::from(body)))
                } else {
                    Ok((StatusCode::OK, Bytes::from(text)))
                }
            }
            Err(_) => file_not_found(&decoded),
        };
    }
    // TS resolves local skills from the booted location's registry: cold
    // (no location read yet for this ref) even builtins are not found;
    // after `GET /api/location` boots the ref they resolve normally. MCP
    // skills above do not depend on that boot.
    if !super::location::is_booted(&location_ref.directory.0) {
        return json(
            StatusCode::NOT_FOUND,
            opencode_api_types::SkillNotFoundError {
                tag: opencode_api_types::SkillNotFoundError::TAG.into(),
                skill: skill_id.to_owned().into(),
                message: format!("Skill not found: {skill_id}"),
            },
        );
    }
    let skills = skills_for(&input).await;
    let Some(skill) = skills.iter().find(|skill| skill.id.as_str() == skill_id) else {
        return json(
            StatusCode::NOT_FOUND,
            opencode_api_types::SkillNotFoundError {
                tag: opencode_api_types::SkillNotFoundError::TAG.into(),
                skill: skill_id.to_owned().into(),
                message: format!("Skill not found: {skill_id}"),
            },
        );
    };
    if decoded == "SKILL.md" {
        let body = split_frontmatter(&skill.content).map(|(_, body)| body).unwrap_or(&skill.content);
        return Ok((StatusCode::OK, Bytes::from(body.to_owned())));
    }
    // Disk skills carry a filesystem path (skill:// ids have no other files).
    let Some(directory) = skill_directory(&input, skill) else { return file_not_found(&decoded) };
    let target = directory.join(&decoded);
    let canonical_dir = match tokio::fs::canonicalize(&directory).await {
        Ok(path) => path,
        Err(_) => return file_not_found(&decoded),
    };
    let canonical = match tokio::fs::canonicalize(&target).await {
        Ok(path) => path,
        Err(_) => return file_not_found(&decoded),
    };
    if !canonical.starts_with(&canonical_dir) {
        return file_not_found(&decoded);
    }
    match tokio::fs::read(&canonical).await {
        Ok(bytes) => Ok((StatusCode::OK, Bytes::from(bytes))),
        Err(_) => file_not_found(&decoded),
    }
}

fn percent_decode_skill_path(raw: &str) -> String {
    super::fs::percent_decode_path_pub(raw)
}

fn is_safe_relative_path(value: &str) -> bool {
    if value.is_empty() || value.contains('\\') || value.contains('\0') || value.contains('?') || value.contains('#') {
        return false;
    }
    if value.starts_with('/') {
        return false;
    }
    // URL-like values (scheme:) are not relative paths.
    if let Some(colon) = value.find(':')
        && value[..colon].chars().all(|c| c.is_ascii_alphabetic())
        && !value[..colon].is_empty()
    {
        return false;
    }
    value.split('/').all(|segment| {
        let decoded = percent_decode_skill_path(segment);
        !decoded.is_empty()
            && decoded != "."
            && decoded != ".."
            && !decoded.contains('/')
            && !decoded.contains('\\')
            && !decoded.contains('\0')
    })
}

fn skill_directory(input: &Input, skill: &SkillInfo) -> Option<std::path::PathBuf> {
    // Disk skills store their directory in `path` minus the SKILL.md suffix when
    // it is a real filesystem path; builtin skill:// ids have no directory.
    let path = skill.path.as_str();
    if path.starts_with("skill://") {
        return None;
    }
    let _ = input;
    let candidate = path.strip_suffix("/SKILL.md").unwrap_or(path);
    Some(std::path::PathBuf::from(candidate))
}

/// `GET /api/experimental/voice/models`: realtime engines' voice models from
/// the bundled catalog, marked available when the provider has a credential
/// (env/config connection). Without a connection the catalog voices list.
/// The default is the first available model, like TS `Voice.models`.
pub(super) async fn voice_models(store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let (models, default) = voice_offered_with_store(store).await;
    json(
        StatusCode::OK,
        serde_json::json!({
            "data": opencode_api_types::ExperimentalVoiceModelsOutput { models, default }
        }),
    )
}

/// `POST /api/experimental/voice/session`: without provider credentials the
/// brokered realtime connect cannot start; mirror TS errors exactly
/// (unknown model → 400 with the offered list, known model → 503 by provider).
pub(super) async fn voice_session(
    body: hyper::body::Incoming,
    store: &Store,
) -> error::Result<hyper::Response<super::PreviewBody>> {
    use http_body_util::BodyExt as _;
    #[derive(serde::Deserialize)]
    struct Input {
        model: String,
        #[serde(default, deserialize_with = "present_opt")]
        #[allow(dead_code)]
        session: Option<serde_json::Value>,
        transport: serde_json::Value,
    }
    fn present_opt<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(hyper::Response::builder()
                .header(hyper::header::CONTENT_TYPE, "application/json")
                .status(status)
                .body(http_body_util::Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(hyper::Response::builder()
                .header(hyper::header::CONTENT_TYPE, "application/json")
                .status(status)
                .body(http_body_util::Full::new(body).boxed_unsync())?);
        }
    };
    let _ = &input.transport;
    let raw_input: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let (models, _default) = crate::commands::serve::preview::catalogs::voice_offered_with_store(store).await;
    let Some(offer) = models.iter().find(|model| model.model == input.model) else {
        let listed = models.iter().map(|model| model.model.as_str()).collect::<Vec<_>>().join(", ");
        let message = format!(
            "Unsupported voice model: {}. This server lists {}.",
            input.model,
            if listed.is_empty() { "none".to_owned() } else { listed }
        );
        let (status, body) = json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError { tag: InvalidRequestError::TAG.into(), message, kind: None, field: None },
        )?;
        return Ok(hyper::Response::builder()
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .status(status)
            .body(http_body_util::Full::new(body).boxed_unsync())?);
    };
    if offer.available {
        // Brokered connect (TS `Realtime.connect`): validate the transport,
        // resolve the provider key from the catalog env vars, and exchange
        // SDP / ephemeral secrets with the provider.
        match voice_broker(offer, &raw_input, store).await {
            Ok(transport) => {
                let (status, body) = json(StatusCode::OK, serde_json::json!({ "data": { "transport": transport } }))?;
                return Ok(hyper::Response::builder()
                    .header(hyper::header::CONTENT_TYPE, "application/json")
                    .status(status)
                    .body(http_body_util::Full::new(body).boxed_unsync())?);
            }
            Err((status, body)) => {
                return Ok(hyper::Response::builder()
                    .header(hyper::header::CONTENT_TYPE, "application/json")
                    .status(status)
                    .body(http_body_util::Full::new(body).boxed_unsync())?);
            }
        }
    }
    let message = match offer.engine.as_str() {
        "openai-live" => {
            "GPT-Live needs an OpenAI API key (a stored key or OPENAI_API_KEY) or an OpenCode Console connection on the server. ChatGPT sign-in can't start voice sessions.".to_owned()
        }
        _ => match offer.provider.as_str() {
            "openai" => "Voice needs an OpenAI API key on the server (a stored key or OPENAI_API_KEY). ChatGPT sign-in can't start voice sessions.".to_owned(),
            "xai" => "Voice needs an xAI API key on the server (a stored key or XAI_API_KEY).".to_owned(),
            "google" => "Voice needs a Google API key on the server (a stored key, GEMINI_API_KEY, GOOGLE_GENERATIVE_AI_API_KEY, or GOOGLE_API_KEY).".to_owned(),
            _ => "Voice needs an API key on the server.".to_owned(),
        },
    };
    let (status, body) = json(
        StatusCode::SERVICE_UNAVAILABLE,
        opencode_api_types::ServiceUnavailableError {
            tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
            message,
            service: Some(offer.provider.clone()),
        },
    )?;
    Ok(hyper::Response::builder()
        .header(hyper::header::CONTENT_TYPE, "application/json")
        .status(status)
        .body(http_body_util::Full::new(body).boxed_unsync())?)
}

/// TS hosted GPT-Live access: the active `opencode` credential (key or
/// oauth access token, never external) plus the model's configured
/// `settings.baseURL`; `orgID` only from credential metadata when present.
async fn hosted_live_access(model_id: &str, store: &Store) -> Option<(String, Option<String>, Option<String>)> {
    let credentials = store.credential_all().await.ok()?;
    let entry = credentials.into_iter().rfind(|entry| entry.active && entry.integration_id.0 == "opencode")?;
    let (api_key, metadata) = match &entry.value {
        opencode_api_types::CredentialValue::Key(key) => {
            if key.key.is_empty() {
                return None;
            }
            (key.key.clone(), key.metadata.clone())
        }
        opencode_api_types::CredentialValue::Oauth(oauth) => {
            if oauth.access.is_empty() {
                return None;
            }
            (oauth.access.clone(), oauth.metadata.clone())
        }
        opencode_api_types::CredentialValue::External(_) | opencode_api_types::CredentialValue::Unknown(_) => {
            return None;
        }
    };
    let org_id =
        metadata.as_ref().and_then(|meta| meta.get("orgID")).and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    // Model base URL from the effective catalog for the preview root (cwd).
    let root = std::env::current_dir().ok()?.to_string_lossy().into_owned();
    let models = all_models_for(&root, store).await.ok()?;
    let model =
        models.iter().find(|model| model.id.as_str() == model_id && model.provider_id.as_str() == "opencode")?;
    let base_url = model.settings.as_ref()?.extra.get("baseURL")?.as_str()?.to_owned();
    if base_url.is_empty() {
        return None;
    }
    Some((api_key, Some(base_url), org_id))
}

/// First non-empty env value among the provider's catalog env names.
fn provider_api_key(provider_id: &str) -> Option<String> {
    catalog_environment(provider_id)
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// The provider rejected the request itself (TS `REJECTED` tags): invalid.
fn voice_rejected(message: String) -> (StatusCode, Bytes) {
    let (status, body) = json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError { tag: InvalidRequestError::TAG.into(), message, kind: None, field: None },
    )
    .unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, Bytes::new()));
    (status, body)
}

fn voice_unavailable(service: &str, message: String) -> (StatusCode, Bytes) {
    let (status, body) = json(
        StatusCode::SERVICE_UNAVAILABLE,
        opencode_api_types::ServiceUnavailableError {
            tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
            message,
            service: Some(service.to_owned()),
        },
    )
    .unwrap_or((StatusCode::INTERNAL_SERVER_ERROR, Bytes::new()));
    (status, body)
}

/// POSTs JSON to a voice provider endpoint with bearer auth (TS `post`).
async fn voice_post_json(
    url: &str,
    api_key: &str,
    body: &serde_json::Value,
    extra_headers: &[(String, String)],
) -> Result<serde_json::Value, String> {
    let mut request = opencode_api::transport::http_client()
        .post(url)
        .bearer_auth(api_key)
        .header("Content-Type", "application/json");
    for (name, value) in extra_headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = opencode_api::transport::fetch(request.json(body)).await.map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|error| format!("invalid response: {error}"))
}

/// Brokered voice session (TS `Realtime.connect`): returns the transport
/// object or an HTTP 400/503 reply tuple.
async fn voice_broker(
    offer: &opencode_api_types::VoiceModel,
    input: &serde_json::Value,
    store: &Store,
) -> Result<serde_json::Value, (StatusCode, Bytes)> {
    let engine = offer.engine.as_str();
    let provider = offer.provider.as_str();
    let transports: &[&str] = match engine {
        "openai-live" => &["webrtc"],
        "openai-realtime" => &["webrtc", "websocket"],
        "xai-realtime" | "gemini-live" => &["websocket"],
        _ => &["websocket"],
    };
    let transport_type = input
        .get("transport")
        .and_then(|transport| transport.get("type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !transports.contains(&transport_type) {
        return Err(voice_rejected(format!(
            "{} only supports {} transport",
            input.get("model").and_then(serde_json::Value::as_str).unwrap_or(""),
            transports.join(", ")
        )));
    }
    // TS `sessionAccess`: a non-OpenCode provider uses its env key; GPT-Live
    // without an OpenAI key falls back to the hosted OpenCode connection at
    // the model's configured `baseURL`, with `x-opencode-org-id` when the
    // stored credential metadata carries one. External credentials and a
    // missing base URL leave access undefined (503 below).
    let hosted = engine == "openai-live" && provider_api_key(provider).is_none();
    let (api_key, base_override, org_id) = if hosted {
        match hosted_live_access(input.get("model").and_then(serde_json::Value::as_str).unwrap_or(""), store).await {
            Some(access) => access,
            None => {
                return Err(voice_unavailable(
                    provider,
                    "GPT-Live needs an OpenAI API key (a stored key or OPENAI_API_KEY) or an OpenCode Console connection on the server. ChatGPT sign-in can't start voice sessions.".into(),
                ));
            }
        }
    } else {
        match provider_api_key(provider) {
            Some(key) => (key, None, None),
            None => return Err(voice_unavailable(provider, "Voice needs an API key on the server.".into())),
        }
    };
    let model = input.get("model").and_then(serde_json::Value::as_str).unwrap_or("");
    let mut session = input.get("session").and_then(serde_json::Value::as_object).cloned().unwrap_or_default();
    session.insert("model".into(), serde_json::json!(model));
    let session = serde_json::Value::Object(session);
    // Env overrides exist only so tests can point the broker at a loopback
    // fake; production defaults are TS's exact bases.
    let openai_base =
        std::env::var("OPENCODE_VOICE_OPENAI_BASE").unwrap_or_else(|_| "https://api.openai.com/v1".into());
    let xai_base = std::env::var("OPENCODE_VOICE_XAI_BASE").unwrap_or_else(|_| "https://api.x.ai/v1".into());
    let google_base = std::env::var("OPENCODE_VOICE_GOOGLE_BASE")
        .unwrap_or_else(|_| "https://generativelanguage.googleapis.com/v1beta".into());
    let (openai, xai, google) = (openai_base.as_str(), xai_base.as_str(), google_base.as_str());
    match engine {
        "openai-live" => {
            let body = serde_json::json!({ "session": session, "transport": input.get("transport").cloned().unwrap_or_default() });
            let base = base_override.as_deref().unwrap_or(openai);
            let extra_headers: Vec<(String, String)> =
                org_id.as_ref().map(|org| vec![("x-opencode-org-id".to_owned(), org.clone())]).unwrap_or_default();
            match voice_post_json(&format!("{base}/live/sessions"), &api_key, &body, &extra_headers).await {
                Ok(data) => Ok(serde_json::json!({
                    "type": "webrtc",
                    "sdp": data.get("transport").and_then(|t| t.get("sdp")).cloned().unwrap_or_default(),
                })),
                Err(message) => Err(voice_unavailable(provider, message)),
            }
        }
        "openai-realtime" if transport_type == "websocket" => {
            let body = serde_json::json!({
                "expires_after": { "anchor": "created_at", "seconds": 60 },
                "session": session,
            });
            match voice_post_json(&format!("{openai}/realtime/client_secrets"), &api_key, &body, &[]).await {
                Ok(data) => Ok(serde_json::json!({
                    "type": "websocket",
                    "url": "wss://api.openai.com/v1/realtime",
                    "token": data.get("value").cloned().unwrap_or_default(),
                    "expiresAt": data.get("expires_at").cloned().unwrap_or_default(),
                })),
                Err(message) => Err(voice_unavailable(provider, message)),
            }
        }
        "openai-realtime" => {
            // WebRTC SDP exchange (multipart form: sdp + session JSON).
            let sdp = input
                .get("transport")
                .and_then(|transport| transport.get("sdp"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let dcid = input.get("transport").and_then(|transport| transport.get("dcid"));
            let url = match dcid {
                Some(value) => format!("{openai}/realtime/calls?dcid={value}"),
                None => format!("{openai}/realtime/calls"),
            };
            let boundary = "opencode-voice-boundary";
            let session_json = serde_json::to_string(&session).unwrap_or_default();
            let body = format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"sdp\"\r\n\r\n{sdp}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"session\"\r\n\r\n{session_json}\r\n--{boundary}--\r\n"
            );
            let response = opencode_api::transport::fetch(
                opencode_api::transport::http_client()
                    .post(&url)
                    .bearer_auth(&api_key)
                    .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
                    .body(body),
            )
            .await
            .map_err(|error| error.to_string());
            match response {
                Ok(response) if response.status().is_success() => {
                    let sdp = response.text().await.unwrap_or_default();
                    Ok(serde_json::json!({ "type": "webrtc", "sdp": sdp }))
                }
                Ok(response) => {
                    Err(voice_unavailable(provider, format!("HTTP {} from voice provider", response.status())))
                }
                Err(message) => Err(voice_unavailable(provider, message)),
            }
        }
        "xai-realtime" => {
            let body = serde_json::json!({ "expires_after": { "seconds": 60 } });
            match voice_post_json(&format!("{xai}/realtime/client_secrets"), &api_key, &body, &[]).await {
                Ok(data) => Ok(serde_json::json!({
                    "type": "websocket",
                    "url": "wss://api.x.ai/v1/realtime",
                    "token": data.get("value").cloned().unwrap_or_default(),
                    "expiresAt": data.get("expires_at").cloned().unwrap_or_default(),
                })),
                Err(message) => Err(voice_unavailable(provider, message)),
            }
        }
        _ => {
            // gemini-live: auth_tokens with x-goog-api-key.
            let now = opencode_util::time::now_ms() as i64;
            let expires_at_ms = now + 60_000;
            let mut setup = session.as_object().cloned().unwrap_or_default();
            setup.insert("model".into(), serde_json::json!(format!("models/{model}")));
            let body = serde_json::json!({
                "uses": 1,
                "expireTime": chrono_rfc3339(now + 30 * 60_000),
                "newSessionExpireTime": chrono_rfc3339(expires_at_ms),
                "bidiGenerateContentSetup": serde_json::Value::Object(setup),
            });
            match voice_post_json(
                &format!("{google}/auth_tokens"),
                &api_key,
                &body,
                &[("x-goog-api-key".into(), api_key.clone())],
            )
            .await
            {
                Ok(data) => Ok(serde_json::json!({
                    "type": "websocket",
                    "url": "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
                    "token": data.get("name").cloned().unwrap_or_default(),
                    "expiresAt": expires_at_ms / 1000,
                })),
                Err(message) => Err(voice_unavailable(provider, message)),
            }
        }
    }
}

/// Milliseconds since epoch → RFC3339 UTC (voice token expiries).
fn chrono_rfc3339(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (hour, minute, second) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

/// Offered voice models + default, shared by models/session (no credentials
/// beyond env/config connections, like `voice_models`).
pub(super) async fn voice_offered_with_store(store: &Store) -> (Vec<opencode_api_types::VoiceModel>, Option<String>) {
    let (mut models, default) = voice_offered();
    let hosted = !provider_has_connection("openai")
        && store
            .credential_all()
            .await
            .map(|entries| {
                entries.iter().any(|entry| {
                    entry.active
                        && entry.integration_id.0 == "opencode"
                        && matches!(
                            entry.value,
                            opencode_api_types::CredentialValue::Key(_) | opencode_api_types::CredentialValue::Oauth(_)
                        )
                })
            })
            .unwrap_or(false);
    if hosted {
        for model in models.iter_mut().filter(|model| model.engine == "openai-live") {
            model.available = true;
        }
    }
    let default = default.or_else(|| models.iter().find(|model| model.available).map(|model| model.model.clone()));
    (models, default)
}

pub(super) fn voice_offered() -> (Vec<opencode_api_types::VoiceModel>, Option<String>) {
    use opencode_api_types::{VoiceModel, VoiceTransportType};
    let engines: [(&str, &str, &str, &[VoiceTransportType]); 4] = [
        ("openai-live", "openai", "live", &[VoiceTransportType::Webrtc]),
        ("openai-realtime", "openai", "realtime", &[VoiceTransportType::Webrtc, VoiceTransportType::Websocket]),
        ("xai-realtime", "xai", "realtime", &[VoiceTransportType::Websocket]),
        ("gemini-live", "google", "bidi-generate-content", &[VoiceTransportType::Websocket]),
    ];
    let mut models: Vec<VoiceModel> = Vec::new();
    for (engine_id, provider, api, transports) in engines {
        let available = provider_has_connection(provider);
        let mut voices = models_dev::voice_entries(provider);
        voices.retain(|voice| voice.api == api);
        voices.sort_by(|a, b| b.release_date.cmp(&a.release_date));
        for voice in voices {
            models.push(VoiceModel {
                model: voice.id,
                name: voice.name,
                engine: engine_id.to_owned(),
                provider: provider.to_owned(),
                transports: transports.to_vec(),
                available,
            });
        }
    }
    if !provider_has_connection("openai") && provider_has_connection("opencode") {
        for model in models.iter_mut().filter(|model| model.engine == "openai-live") {
            model.available = true;
        }
    }
    let default = models.iter().find(|model| model.available).map(|model| model.model.clone());
    (models, default)
}

fn provider_has_connection(provider_id: &str) -> bool {
    // Env vars from the catalog snapshot for this provider (plus config apiKey
    // is not carried here: the voice route runs on the global config location,
    // and inline `OPENCODE_CONFIG_CONTENT` providers are not voice sources in TS
    // either — connections come from env/integrations).
    let names = catalog_environment(provider_id);
    names.iter().any(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()))
}

pub(super) async fn reference_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "reference lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let references = references_for(&input);
    json(StatusCode::OK, ReferenceListOutput { location: location_ref, data: references })
}

/// Available providers for a root (TS `Provider.available`), for the
/// plugin host's `provider.list`.
pub(super) async fn available_providers_for_root(root: &str, store: &Store) -> Vec<opencode_api_types::ProviderInfo> {
    let (_, input) = match input_for(None, Some(root), store, "provider lookup").await {
        Ok(pair) => pair,
        Err(_) => return Vec::new(),
    };
    available_providers(&input, providers_for(&input))
}

/// Any catalog provider for a root by id (TS `Provider.get` source
/// registry), for the plugin host's `provider.get`.
pub(super) async fn provider_for_root(
    root: &str,
    store: &Store,
    provider_id: &str,
) -> Option<opencode_api_types::ProviderInfo> {
    let (_, input) = match input_for(None, Some(root), store, "provider lookup").await {
        Ok(pair) => pair,
        Err(_) => return None,
    };
    providers_for(&input).into_iter().find(|p| p.id.as_str() == provider_id)
}

pub(super) async fn provider_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "provider lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let providers = available_providers(&input, providers_for(&input));
    json(StatusCode::OK, ProviderListOutput { location: location_ref, data: providers })
}

pub(super) async fn provider_get(
    provider_id: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "provider lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let providers = providers_for(&input);
    match providers.into_iter().find(|provider| provider.id.as_str() == provider_id) {
        Some(provider) => {
            json(StatusCode::OK, opencode_api_types::ProviderGetOutput { location: location_ref, data: provider })
        }
        None => json(
            StatusCode::NOT_FOUND,
            ProviderNotFoundError {
                tag: ProviderNotFoundError::TAG.into(),
                provider_id: provider_id.to_owned(),
                message: format!("Provider not found: {provider_id}"),
            },
        ),
    }
}

/// Every catalog model for a location before availability filtering
/// (`Model.available` of all types, for `Generate.missing` resolution).
pub(super) async fn all_models_for(root: &str, store: &Store) -> error::Result<Vec<opencode_api_types::ModelInfo>> {
    let (_, input) = match input_for(None, Some(root), store, "model lookup").await {
        Ok(pair) => pair,
        Err(_) => return Ok(Vec::new()),
    };
    Ok(models_for(&input))
}

/// Stateless `generate.*` resolution input for an explicit root (TS
/// global-config location): same catalog fold as `all_models_for`, plus the
/// location default model for the no-model fallback.
/// Enabled models for a root, optionally filtered by TS model types
/// (chat by default), for the plugin host's `model.list`.
pub(super) async fn models_for_root(
    root: &str,
    store: &Store,
    types: Option<&[String]>,
) -> Vec<opencode_api_types::ModelInfo> {
    let (_, input) = match input_for(None, Some(root), store, "model lookup").await {
        Ok(pair) => pair,
        Err(_) => return Vec::new(),
    };
    models_for(&input)
        .into_iter()
        .filter(|model| {
            model.enabled
                && match types {
                    Some(wanted) => wanted.iter().any(|t| model.r#type.as_deref() == Some(t.as_str())),
                    None => is_chat(model),
                }
        })
        .collect()
}

/// Default model for a root, for the plugin host's `model.default`.
pub(super) async fn default_model_for_root(root: &str, store: &Store) -> Option<opencode_api_types::ModelInfo> {
    let (_, input) = match input_for(None, Some(root), store, "model lookup").await {
        Ok(pair) => pair,
        Err(_) => return None,
    };
    default_model(&input, store).await
}

pub(super) async fn stateless_resolve_for(
    root: &str,
    store: &Store,
) -> error::Result<(Vec<opencode_api_types::ModelInfo>, Option<opencode_api_types::ModelInfo>)> {
    let (_, input) = match input_for(None, Some(root), store, "model lookup").await {
        Ok(pair) => pair,
        Err(_) => return Ok((Vec::new(), None)),
    };
    let models = models_for(&input);
    let enabled_chat: Vec<opencode_api_types::ModelInfo> =
        models.iter().filter(|model| model.enabled && is_chat(model)).cloned().collect();
    let default = default_model(&input, store).await;
    Ok((enabled_chat, default))
}

pub(super) async fn model_list(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "model lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    // TS `server.model` lists `Model.available(types)`: no `types` means chat
    // models only (TS splits non-chat types out of the default listing).
    let types = query_values(query, "types");
    let models: Vec<ModelInfo> = models_for(&input)
        .into_iter()
        .filter(|model| {
            model.enabled
                && match types.as_deref() {
                    Some(wanted) => wanted.iter().any(|t| model.r#type.as_deref() == Some(t.as_str())),
                    None => is_chat(model),
                }
        })
        .collect();
    json(StatusCode::OK, ModelListOutput { location: location_ref, data: models })
}

pub(super) async fn model_default(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, input) = match input_for(query, directory_header, store, "model lookup").await {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let data = default_model(&input, store).await;
    json(StatusCode::OK, ModelDefaultOutput { location: location_ref, data })
}

// ---------------------------------------------------------------------------
// Shared input
// ---------------------------------------------------------------------------

struct Input {
    root: String,
    entries: Vec<ConfigEntry>,
    paths: Option<Paths>,
    home: String,
    local: Vec<LocalProvider>,
    /// TS `openai.ts`/`openai-context-caps.ts` load state: the active
    /// `openai` OAuth credential when it is a ChatGPT sign-in
    /// (`chatgpt-browser`/`chatgpt-headless`/`chatgpt-token-sharing`),
    /// plus its `accountID` metadata for the Codex headers.
    chatgpt_account_id: Option<String>,
    /// TS `OpenAISubscriptionModels.live()` state for the token-sharing
    /// sign-in: account model list (slug → sorted tier ids) when loaded.
    live_account_models: Option<std::collections::HashMap<String, Vec<String>>>,
    /// Integration ids with at least one stored credential (TS
    /// `integrations.list()` connections deciding provider availability).
    credentialed_integrations: std::collections::HashSet<String>,
    /// TS `google-ai-plan` load state: the active `google-ai-plan`
    /// OAuth credential (method `google`) signs the plan in, which
    /// seeds the plan models from the catalog `google` provider.
    google_plan_signed_in: bool,
}

/// Resolve the requested location like the other scoped reads: a missing location is the
/// public 404, the project is persisted best-effort, and entries follow TS load order.
async fn input_for(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
    operation: &str,
) -> Result<(opencode_api_types::LocationPublicRef, Input), (StatusCode, Bytes)> {
    let (location_ref, root) = match location::requested(query, directory_header) {
        Ok(pair) => pair,
        Err(error) => {
            return Err(match unexpected(operation, error) {
                Ok(reply) => reply,
                Err(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Bytes::from_static(b"{\"_tag\":\"UnknownError\",\"message\":\"Server failed to handle the request. Check server logs for details.\"}"),
                ),
            });
        }
    };
    if let Err(error) = location::readable(&root) {
        return Err(match location::lookup_error(operation, location_ref.clone(), error) {
            Ok(reply) => reply,
            Err(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Bytes::from_static(b"{\"_tag\":\"UnknownError\",\"message\":\"Server failed to handle the request. Check server logs for details.\"}"),
            ),
        });
    }
    let _ = super::startup::resolve_and_persist_best_effort(store, &root).await;
    let entries = super::startup::entries_for(&root).await.unwrap_or_default();
    let local = catalog_local::discover(&entries).await;
    let paths = Paths::from_env().ok();
    let home = paths.as_ref().map(|paths| paths.home.to_string_lossy().into_owned()).unwrap_or_default();
    let (chatgpt_account_id, credentialed_integrations, live_account_models, google_plan_signed_in) =
        credential_state(store).await;
    Ok((
        location_ref,
        Input {
            root,
            entries,
            paths,
            home,
            local,
            chatgpt_account_id,
            credentialed_integrations,
            live_account_models,
            google_plan_signed_in,
        },
    ))
}

/// Every `name` query value: repeated keys and comma-separated lists both
/// contribute (TS query decoding for the `types` array param).
fn query_values(query: Option<&str>, name: &str) -> Option<Vec<String>> {
    let mut values: Vec<String> = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        if key == name {
            values.extend(value.split(',').map(str::to_owned));
        }
    }
    if values.is_empty() { None } else { Some(values) }
}

fn documents(entries: &[ConfigEntry]) -> Vec<&ConfigEntryDocumentInfo> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ConfigEntry::Document(document) => Some(&document.info),
            _ => None,
        })
        .collect()
}

fn directories(entries: &[ConfigEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            ConfigEntry::Directory(directory) => Some(directory.path.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

fn latest<T>(entries: &[ConfigEntry], pick: impl Fn(&ConfigEntryDocumentInfo) -> Option<T>) -> Option<T> {
    entries.iter().rev().find_map(|entry| match entry {
        ConfigEntry::Document(document) => pick(&document.info),
        _ => None,
    })
}

/// TS `Flag.resolve` for the flags these catalogs read: `OPENCODE_FLAGS` (`key`, `-key`,
/// `all`), then `experimental.<key>` from the latest document that sets `experimental`,
/// then `all_flags` from the latest document that sets it, then on for local/dev
/// channels. This preview is a local build. Opt-in-only flags (`todo`, `env_secrets`,
/// `model_speeds`) skip wildcards and default off.
fn flag_enabled(entries: &[ConfigEntry], key: &str) -> bool {
    let overrides = std::env::var("OPENCODE_FLAGS").unwrap_or_default();
    let mut all = false;
    let mut explicit: Option<bool> = None;
    for part in overrides.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(name) = part.strip_prefix('-') {
            if name == "all" {
                all = false;
            } else if name == key {
                explicit = Some(false);
            }
        } else if part == "all" {
            all = true;
        } else if part == key {
            explicit = Some(true);
        }
    }
    let opt_in_only = matches!(key, "todo" | "env_secrets" | "model_speeds");
    if let Some(value) = explicit {
        return value;
    }
    if all && !opt_in_only {
        return true;
    }
    if let Some(experimental) = latest(entries, |info| info.experimental.clone())
        && let Some(value) = experimental_flag(&experimental, key)
    {
        return value;
    }
    let all_flags = latest(entries, |info| info.experimental.as_ref().and_then(|experimental| experimental.all_flags));
    if all_flags == Some(true) && !opt_in_only {
        return true;
    }
    !opt_in_only
}

fn experimental_flag(
    experimental: &opencode_api_types::ConfigEntryDocumentInfoExperimental,
    key: &str,
) -> Option<bool> {
    match key {
        "full_codemode" => experimental.full_codemode,
        "home_memory" => experimental.home_memory,
        "opencode_api" => experimental.opencode_api,
        "codemode_agents" => experimental.codemode_agents,
        "model_speeds" => experimental.model_speeds,
        "model_promotions" => experimental.model_promotions,
        _ => None,
    }
}

fn truthy_env(name: &str) -> bool {
    let value = std::env::var(name).unwrap_or_default();
    value == "1" || value.to_lowercase() == "true"
}

fn claude_disabled() -> bool {
    truthy_env("OPENCODE_DISABLE_CLAUDE_CODE") || truthy_env("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS")
}

fn project_config_disabled() -> bool {
    truthy_env("OPENCODE_CONFIG_PROJECT_DISABLE") || truthy_env("OPENCODE_DISABLE_PROJECT_CONFIG")
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

fn rule(action: &str, resource: &str, effect: PermissionEffect) -> PermissionRule {
    PermissionRule { action: action.into(), resource: resource.into(), effect }
}

pub(super) fn default_permissions_pub() -> PermissionRuleset {
    default_permissions()
}

fn default_permissions() -> PermissionRuleset {
    vec![
        rule("*", "*", PermissionEffect::Allow),
        rule("read", "*.env", PermissionEffect::Ask),
        rule("read", "*.env.*", PermissionEffect::Ask),
        rule("read", "*.env.example", PermissionEffect::Allow),
    ]
}

fn builtin_agents(home: &str, full_codemode: bool) -> Vec<AgentInfo> {
    let plan_dir = Path::new(home).join(".opencode").join("plan").to_string_lossy().into_owned();
    let selected = format!(
        "You are in Plan mode. Discuss the plan with the user directly in the conversation. Do not create or update plan files unless the user explicitly asks you to; when they do, write them only in:\n{plan_dir}\n\nDo not modify any other files or ask a subagent to do so.\n\nYou remain in Plan mode until the user switches agents. If the user asks you to implement changes, do not do so. Tell them they need to switch agents."
    );
    let unselected = "You are no longer the Plan agent, so you are NO LONGER in Plan mode. The previous Plan restrictions no longer apply. Any Plan mode instructions from earlier in this conversation are no longer active.";

    let mut build = base_agent("build", "Build");
    build.description = Some("The default agent. Executes tools based on configured permissions.".into());
    build.mode = AgentInfoMode::Primary;
    build.permissions.push(rule("question", "*", PermissionEffect::Allow));

    let mut general = base_agent("general", "General");
    general.description = Some(
        "General-purpose agent for researching complex questions and executing multi-step tasks. Use this agent to execute multiple units of work in parallel.".into(),
    );
    general.mode = AgentInfoMode::Subagent;
    general.permissions.push(rule("question", "*", PermissionEffect::Deny));
    general.permissions.push(rule("subagent", "*", PermissionEffect::Deny));

    let mut explore = base_agent("explore", "Explore");
    explore.description = Some(
        "Read-only search agent for broad searches, when an answer means looking across many files, directories, or naming conventions and you only need the conclusion, not the file contents. It works from excerpts rather than whole files, so it finds code but doesn't review or audit it.".into(),
    );
    explore.system = Some(PROMPT_EXPLORE.into());
    explore.mode = AgentInfoMode::Subagent;
    explore.permissions.extend([
        rule("*", "*", PermissionEffect::Deny),
        rule("shell", "*", PermissionEffect::Allow),
        rule("grep", "*", PermissionEffect::Allow),
        rule("glob", "*", PermissionEffect::Allow),
        rule("webfetch", "*", PermissionEffect::Allow),
        rule("websearch", "*", PermissionEffect::Allow),
        rule("read", "*", PermissionEffect::Allow),
        rule("read", "*.env", PermissionEffect::Ask),
        rule("read", "*.env.*", PermissionEffect::Ask),
        rule("read", "*.env.example", PermissionEffect::Allow),
        rule("subagent", "*", PermissionEffect::Deny),
        rule("external_directory", "*", PermissionEffect::Allow),
    ]);
    if full_codemode {
        explore.permissions.push(rule("execute", "*", PermissionEffect::Allow));
    }

    let mut compaction = base_agent("compaction", "Compaction");
    compaction.mode = AgentInfoMode::Primary;
    compaction.hidden = true;

    let mut title = base_agent("title", "Title");
    title.mode = AgentInfoMode::Primary;
    title.hidden = true;
    title.system = Some(PROMPT_TITLE.into());
    title.permissions.push(rule("*", "*", PermissionEffect::Deny));

    let mut summary = base_agent("summary", "Summary");
    summary.mode = AgentInfoMode::Primary;
    summary.hidden = true;
    summary.system = Some(PROMPT_SUMMARY.into());
    summary.permissions.push(rule("*", "*", PermissionEffect::Deny));

    let mut plan = base_agent("plan", "Plan");
    plan.description =
        Some("Read-only agent for exploring the codebase and planning work before implementation.".into());
    plan.mode = AgentInfoMode::Primary;
    plan.instructions =
        Some(AgentInfoInstructions::Object(AgentInfoInstructionsObject { selected, unselected: unselected.into() }));
    plan.permissions.push(rule("question", "*", PermissionEffect::Allow));
    plan.permissions.push(rule("edit", "*", PermissionEffect::Deny));
    plan.permissions.push(rule("edit", &format!("{plan_dir}/*"), PermissionEffect::Allow));

    vec![build, general, explore, compaction, title, summary, plan]
}

fn base_agent(id: &str, name: &str) -> AgentInfo {
    AgentInfo {
        id: id.into(),
        name: name.into(),
        model: None,
        request: ProviderRequest::default(),
        system: None,
        instructions: None,
        description: None,
        mode: AgentInfoMode::Primary,
        hidden: false,
        color: None,
        steps: None,
        permissions: default_permissions(),
    }
}

type AgentOverlay = opencode_api_types::ConfigEntryDocumentInfoAgentsValue;

async fn agents_for(input: &Input) -> Vec<AgentInfo> {
    let full_codemode = flag_enabled(&input.entries, "full_codemode");
    let mut agents: IndexMap<String, AgentInfo> = IndexMap::new();
    for agent in builtin_agents(&input.home, full_codemode) {
        agents.insert(agent.id.as_str().to_owned(), agent);
    }

    // TS ConfigAgentPlugin.load flattens documents in entry order; a directory entry
    // contributes its markdown agents at its own position (after that directory's
    // document), so overlaid order follows the entry list, not documents first.
    let mut overlays: Vec<(String, AgentOverlay)> = Vec::new();
    let mut global_permissions: PermissionRuleset = Vec::new();
    for entry in &input.entries {
        match entry {
            ConfigEntry::Document(document) => {
                if let Some(rules) = &document.info.permissions {
                    global_permissions.extend(rules.clone());
                }
                if let Some(defined) = &document.info.agents {
                    for (id, item) in defined {
                        overlays.push((id.clone(), item.clone()));
                    }
                }
            }
            ConfigEntry::Directory(directory) => {
                overlays.extend(discover_agents(directory.path.as_str()).await);
            }
            ConfigEntry::Unknown(_) => {}
        }
    }
    let expanded_global = expand_permissions(global_permissions, &input.home);
    let configured_default = latest(&input.entries, |info| info.default_agent.clone());

    // Every agent present now receives the global rules before any overlay runs; an
    // agent created by an overlay receives them too, ahead of its own permissions.
    for agent in agents.values_mut() {
        agent.permissions.extend(expanded_global.iter().cloned());
    }

    for (id, item) in &overlays {
        if item.disabled == Some(true) {
            agents.shift_remove(id);
            continue;
        }
        let exists = agents.contains_key(id);
        let entry = agents.entry(id.clone()).or_insert_with(|| base_agent(id, id));
        if !exists {
            entry.permissions.extend(expanded_global.iter().cloned());
        }
        if let Some(model) = &item.model {
            entry.model = model_ref(model);
        }
        if let Some(request) = &item.request {
            if let Some(headers) = &request.headers {
                entry.request.headers.extend(headers.clone());
            }
            if let Some(body) = &request.body {
                entry.request.body.extend(body.clone());
            }
        }
        if let Some(system) = &item.system {
            entry.system = Some(system.clone());
        }
        if let Some(description) = &item.description {
            entry.description = Some(description.clone());
        }
        if let Some(mode) = &item.mode {
            entry.mode = mode.clone();
        }
        if let Some(hidden) = item.hidden {
            entry.hidden = hidden;
        }
        if let Some(color) = &item.color {
            entry.color = Some(color.clone().into());
        }
        if let Some(steps) = item.steps {
            entry.steps = Some(steps);
        }
        if let Some(permissions) = &item.permissions {
            entry.permissions.extend(expand_permissions(permissions.clone(), &input.home));
        }
    }

    // The browser plugin appends its deny rules after config, to every agent.
    for agent in agents.values_mut() {
        agent.permissions.push(rule("browser", "*", PermissionEffect::Deny));
        agent.permissions.push(rule("skill", "browser", PermissionEffect::Deny));
    }

    let values: Vec<AgentInfo> = agents.into_values().collect();
    order_agents(values, configured_default.as_deref())
}

fn order_agents(mut agents: Vec<AgentInfo>, configured_default: Option<&str>) -> Vec<AgentInfo> {
    fn selectable(agent: &AgentInfo) -> bool {
        agent.mode != AgentInfoMode::Subagent && !agent.hidden
    }
    let selected = configured_default
        .and_then(|id| agents.iter().find(|agent| agent.id.as_str() == id && selectable(agent)))
        .or_else(|| agents.iter().find(|agent| agent.id.as_str() == "build" && selectable(agent)))
        .or_else(|| agents.iter().find(|agent| selectable(agent)));
    if let Some(selected) = selected {
        let id = selected.id.clone();
        if let Some(index) = agents.iter().position(|agent| agent.id == id) {
            let agent = agents.remove(index);
            agents.insert(0, agent);
        }
    }
    agents
}

fn model_ref(selection: &ConfigEntryDocumentInfoModel) -> Option<ModelRef> {
    match selection {
        ConfigEntryDocumentInfoModel::String(short) => parse_model_ref(short.as_str()),
        ConfigEntryDocumentInfoModel::Object(object) => Some(ModelRef {
            id: object.model.clone(),
            provider_id: object.provider_id.clone().into(),
            variant: object.variant.clone(),
        }),
        ConfigEntryDocumentInfoModel::Unknown(_) => None,
    }
}

fn parse_model_ref(input: &str) -> Option<ModelRef> {
    let end = input.find('/')?;
    if end == 0 {
        return None;
    }
    let provider = &input[..end];
    let rest = &input[end + 1..];
    let (id, variant) = match rest.find('#') {
        Some(hash) => (&rest[..hash], Some(rest[hash + 1..].to_owned())),
        None => (rest, None),
    };
    if id.is_empty()
        || provider.contains('#')
        || variant.as_deref().is_some_and(|value| value.is_empty() || value.contains('#'))
    {
        return None;
    }
    Some(ModelRef { id: id.to_owned(), provider_id: provider.into(), variant })
}

fn expand_permissions(rules: PermissionRuleset, home: &str) -> PermissionRuleset {
    rules
        .into_iter()
        .map(|mut rule| {
            if is_path_action(&rule.action) {
                rule.resource = expand_home(&rule.resource, home);
            }
            rule
        })
        .collect()
}

fn is_path_action(action: &str) -> bool {
    matches!(action, "external_directory" | "read" | "edit")
}

fn expand_home(resource: &str, home: &str) -> String {
    if resource == "~" || resource == "$HOME" {
        return home.to_owned();
    }
    let relative = resource
        .strip_prefix("~/")
        .or_else(|| resource.strip_prefix("$HOME/"))
        .or_else(|| resource.strip_prefix("$HOME\\"));
    match relative {
        Some(relative) => Flavor::Posix.join(&[home, relative]),
        None => resource.to_owned(),
    }
}

async fn discover_agents(directory: &str) -> Vec<(String, AgentOverlay)> {
    let mut out = Vec::new();
    for (name, primary) in [("agent", false), ("agents", false), ("mode", true), ("modes", true)] {
        let dir = Path::new(directory).join(name);
        let mut files = Vec::new();
        collect_markdown(&dir, &mut files).await;
        files.sort();
        for file in files {
            if let Ok(content) = tokio::fs::read_to_string(&file).await
                && let Some(pair) = decode_agent_markdown(directory, &file, &content, primary)
            {
                out.push(pair);
            }
        }
    }
    out
}

fn collect_markdown<'a>(
    dir: &'a Path,
    out: &'a mut Vec<PathBuf>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else { return };
        let mut items = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            items.push(entry);
        }
        for entry in items {
            let path = entry.path();
            let Ok(file_type) = entry.file_type().await else { continue };
            let is_dir = file_type.is_dir()
                || (file_type.is_symlink()
                    && tokio::fs::metadata(&path).await.map(|meta| meta.is_dir()).unwrap_or(false));
            if is_dir {
                collect_markdown(&path, out).await;
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(path);
            }
        }
    })
}

fn decode_agent_markdown(
    directory: &str,
    filepath: &Path,
    content: &str,
    primary: bool,
) -> Option<(String, AgentOverlay)> {
    let (data, body) = parse_frontmatter(content)?;
    let name = match data.get("name") {
        Some(serde_json::Value::String(name)) => name.clone(),
        _ => {
            let relative = relative_path(directory, filepath).replace('\\', "/");
            let stripped = strip_prefix_any(&relative, &["agent/", "agents/", "mode/", "modes/"]);
            stripped.strip_suffix(".md").unwrap_or(stripped).to_owned()
        }
    };
    let native_keys = ["permissions", "request", "system", "disabled"];
    let unsupported: Vec<&String> = data.keys().filter(|key| !agent_field_keys().contains(&key.as_str())).collect();
    let legacy = !unsupported.is_empty() && !data.keys().any(|key| native_keys.contains(&key.as_str()));
    let mut value = if legacy {
        migrate_legacy_agent(&data, body.trim())?
    } else {
        let mut object = data.clone();
        join_legacy_variant(&mut object);
        object.insert("system".into(), serde_json::Value::String(body.trim().to_owned()));
        object.remove("name");
        object.remove("variant");
        serde_json::from_value::<AgentOverlay>(serde_json::Value::Object(object)).ok()?
    };
    if primary {
        value.mode = Some(AgentInfoMode::Primary);
    }
    Some((name, value))
}

fn agent_field_keys() -> Vec<&'static str> {
    vec![
        "name",
        "variant",
        "model",
        "request",
        "system",
        "description",
        "mode",
        "hidden",
        "color",
        "steps",
        "disabled",
        "permissions",
    ]
}

fn join_legacy_variant(object: &mut serde_json::Map<String, serde_json::Value>) {
    let Some(model) = object.get("model").and_then(serde_json::Value::as_str).map(ToOwned::to_owned) else {
        return;
    };
    if model.contains('#') {
        return;
    }
    let Some(variant) = object.get("variant").and_then(serde_json::Value::as_str).map(ToOwned::to_owned) else {
        return;
    };
    if variant.is_empty() || variant.contains('#') {
        return;
    }
    object.insert("model".into(), serde_json::json!(format!("{model}#{variant}")));
}

fn migrate_legacy_agent(data: &serde_json::Map<String, serde_json::Value>, body: &str) -> Option<AgentOverlay> {
    // ConfigAgentV1 decode + normalize, then ConfigMigrateV1.migrateAgent.
    let known = [
        "model",
        "variant",
        "temperature",
        "top_p",
        "prompt",
        "tools",
        "disable",
        "description",
        "mode",
        "hidden",
        "options",
        "color",
        "steps",
        "maxSteps",
        "permission",
        "name",
    ];
    let mut body_map: IndexMap<String, serde_json::Value> = IndexMap::new();
    if let Some(options) = data.get("options").and_then(serde_json::Value::as_object) {
        for (key, value) in options {
            body_map.insert(key.clone(), value.clone());
        }
    }
    for (key, value) in data {
        if !known.contains(&key.as_str()) {
            body_map.insert(key.clone(), value.clone());
        }
    }
    if let Some(temperature) = data.get("temperature") {
        body_map.insert("temperature".into(), temperature.clone());
    }
    if let Some(top_p) = data.get("top_p") {
        body_map.insert("top_p".into(), top_p.clone());
    }
    let model = data.get("model").and_then(serde_json::Value::as_str).map(|model| {
        match data.get("variant").and_then(serde_json::Value::as_str) {
            Some(variant) if !variant.is_empty() && !variant.contains('#') && !model.contains('#') => {
                format!("{model}#{variant}")
            }
            _ => model.to_owned(),
        }
    });
    // migrateAgent decodes the selection and drops the file on failure; a selection
    // that does not parse simply contributes no model here.
    let model_selection = model.as_deref().and_then(parse_model_ref).map(|reference| {
        let mut object = serde_json::json!({
            "providerID": reference.provider_id.as_str(),
            "model": reference.id,
        });
        if let Some(variant) = reference.variant {
            object["variant"] = serde_json::json!(variant);
        }
        serde_json::from_value::<ConfigEntryDocumentInfoModel>(object)
            .unwrap_or(ConfigEntryDocumentInfoModel::Unknown(serde_json::Value::Null))
    });
    let mode = data.get("mode").and_then(serde_json::Value::as_str).map(|mode| match mode {
        "subagent" => AgentInfoMode::Subagent,
        "all" => AgentInfoMode::All,
        _ => AgentInfoMode::Primary,
    });
    let color = data
        .get("color")
        .and_then(serde_json::Value::as_str)
        .map(|color| if color.starts_with('#') { color.to_owned() } else { "#aaaaaa".to_owned() });
    let steps = data
        .get("steps")
        .and_then(serde_json::Value::as_i64)
        .or_else(|| data.get("maxSteps").and_then(serde_json::Value::as_i64));
    let request = if body_map.is_empty() {
        None
    } else {
        Some(opencode_api_types::ConfigEntryDocumentInfoAgentsValueRequest {
            headers: None,
            body: Some(body_map.into_iter().collect()),
        })
    };
    let permissions = legacy_permissions(data).map(|rules| {
        rules
            .into_iter()
            .map(|rule| PermissionRule { action: renamed_tool(&rule.action), ..rule })
            .collect::<PermissionRuleset>()
    });
    Some(AgentOverlay {
        model: model_selection,
        request,
        system: Some(body.to_owned()),
        description: data.get("description").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        mode,
        hidden: data.get("hidden").and_then(serde_json::Value::as_bool),
        color,
        steps,
        disabled: data.get("disabled").or_else(|| data.get("disable")).and_then(serde_json::Value::as_bool),
        permissions,
    })
}

fn legacy_permissions(data: &serde_json::Map<String, serde_json::Value>) -> Option<PermissionRuleset> {
    // V1 normalize folds `tools` booleans into permission entries, then `permission`
    // overrides by action. Rules are last-match-by-action, kept in first-push order.
    fn push_rule(
        rules: &mut Vec<PermissionRule>,
        by_action: &mut HashMap<String, usize>,
        action: String,
        resource: String,
        effect: PermissionEffect,
    ) {
        if let Some(index) = by_action.get(&action).copied() {
            if resource == "*" {
                rules[index].effect = effect;
            } else {
                rules.push(PermissionRule { action, resource, effect });
            }
        } else {
            by_action.insert(action.clone(), rules.len());
            rules.push(PermissionRule { action, resource, effect });
        }
    }
    let mut rules: Vec<PermissionRule> = Vec::new();
    let mut by_action: HashMap<String, usize> = HashMap::new();
    if let Some(tools) = data.get("tools").and_then(serde_json::Value::as_object) {
        for (tool, enabled) in tools {
            let action = normalize_v1_action(tool);
            let effect =
                if enabled.as_bool().unwrap_or(false) { PermissionEffect::Allow } else { PermissionEffect::Deny };
            push_rule(&mut rules, &mut by_action, action, "*".into(), effect);
        }
    }
    if let Some(permission) = data.get("permission") {
        match permission {
            serde_json::Value::String(effect) => {
                push_rule(&mut rules, &mut by_action, "*".into(), "*".into(), effect_from(effect))
            }
            serde_json::Value::Object(entries) => {
                for (key, rule) in entries {
                    let action = normalize_v1_action(key);
                    match rule {
                        serde_json::Value::String(effect) => {
                            push_rule(&mut rules, &mut by_action, action, "*".into(), effect_from(effect));
                        }
                        serde_json::Value::Object(resources) => {
                            for (resource, effect) in resources {
                                if let Some(effect) = effect.as_str().map(effect_from) {
                                    rules.push(PermissionRule {
                                        action: action.clone(),
                                        resource: resource.clone(),
                                        effect,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if rules.is_empty() { None } else { Some(rules) }
}

fn normalize_v1_action(action: &str) -> String {
    match action {
        "write" | "patch" | "apply_patch" => "edit".into(),
        "task" => "subagent".into(),
        "bash" => "shell".into(),
        other => renamed_tool(other),
    }
}

fn effect_from(value: &str) -> PermissionEffect {
    PermissionEffect::from(value)
}

fn renamed_tool(action: &str) -> String {
    match action {
        "experimental_image_generate" => "generate_image".into(),
        "experimental_video_generate" => "generate_video".into(),
        other => other.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

async fn commands_for(input: &Input) -> Vec<CommandInfo> {
    let loaded = super::plugin::loaded_locals(&input.root).await;
    commands_for_loaded(input, loaded).await
}

async fn commands_for_loaded(
    input: &Input,
    loaded: Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>>,
) -> Vec<CommandInfo> {
    let mut commands: IndexMap<String, CommandInfo> = IndexMap::new();
    let mut add = |name: &str, description: Option<String>| {
        commands.insert(name.to_owned(), CommandInfo { name: name.to_owned(), description });
    };
    add("init", Some("guided AGENTS.md setup".into()));
    add("review", Some("review changes [commit|branch|pr], defaults to uncommitted".into()));
    add("goal", Some("keep working until an objective is met [pause|resume|clear]".into()));
    if latest(&input.entries, |info| info.automations).unwrap_or(true) {
        add(
            "automation",
            Some("create an automation, or list, update, pause, resume and delete this project's automations".into()),
        );
    }

    for entry in &input.entries {
        match entry {
            ConfigEntry::Document(document) => {
                if let Some(defined) = &document.info.commands {
                    for (name, command) in defined {
                        add(name, command.description.clone());
                    }
                }
            }
            ConfigEntry::Directory(directory) => {
                for (name, description) in discover_commands(directory.path.as_str()).await {
                    add(&name, description);
                }
            }
            ConfigEntry::Unknown(_) => {}
        }
    }
    // Commands registered by executed local plugins (TS command registry):
    // appended after config/markdown, keyed by name like the rest.
    for plugin in &loaded {
        for command in &plugin.commands {
            add(&command.name, command.description.clone());
        }
    }
    commands.into_values().collect()
}

async fn discover_commands(directory: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for source in ["command", "commands"] {
        let dir = Path::new(directory).join(source);
        let mut files = Vec::new();
        collect_markdown(&dir, &mut files).await;
        files.sort();
        for file in files {
            if let Ok(content) = tokio::fs::read_to_string(&file).await
                && let Some((data, _body)) = parse_frontmatter(&content)
            {
                let relative = relative_path(directory, &file).replace('\\', "/");
                let stripped = strip_prefix_any(&relative, &["command/", "commands/"]);
                let name = stripped.strip_suffix(".md").unwrap_or(stripped).to_owned();
                let description = data.get("description").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                out.push((name, description));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

async fn skills_for(input: &Input) -> Vec<SkillInfo> {
    skills_for_parts(input, true, super::pluginexec::skill_transforms_for_root(&input.root)).await
}

/// Pre-external skill snapshot used to replay editor callbacks.
pub(super) async fn skill_base_for_root(root: &str, store: &Store) -> Vec<SkillInfo> {
    match input_for(None, Some(root), store, "skill lookup").await {
        Ok((_, input)) => skills_for_parts(&input, false, Vec::new()).await,
        Err(_) => Vec::new(),
    }
}

/// Current external-plugin skill state, before post built-ins/config.
pub(super) async fn skill_external_for_root(root: &str, store: &Store) -> Vec<SkillInfo> {
    match input_for(None, Some(root), store, "skill lookup").await {
        Ok((_, input)) => {
            let ops = super::pluginexec::skill_transforms_for_root(root);
            skills_for_parts(&input, false, ops).await
        }
        Err(_) => Vec::new(),
    }
}

async fn skills_for_parts(
    input: &Input,
    include_post: bool,
    external_ops: Vec<super::pluginexec::SkillTransformOp>,
) -> Vec<SkillInfo> {
    let mut skills: IndexMap<String, SkillInfo> = IndexMap::new();
    let add = |skills: &mut IndexMap<String, SkillInfo>, skill: SkillInfo| {
        skills.insert(skill.id.as_str().to_owned(), skill);
    };

    let opencode_content = if flag_enabled(&input.entries, "opencode_api") {
        replace_api_section(OPENCODE_SKILL, OPENCODE_API_SKILL)
    } else {
        OPENCODE_SKILL.to_owned()
    };
    add(
        &mut skills,
        SkillInfo {
            id: "opencode".into(),
            name: "OpenCode".into(),
            description: Some(OPENCODE_DESCRIPTION.into()),
            autoinvoke: None,
            path: "skill://opencode/SKILL.md".into(),
            content: opencode_content,
        },
    );
    add(
        &mut skills,
        SkillInfo {
            id: "report".into(),
            name: "Report".into(),
            description: Some(REPORT_DESCRIPTION.into()),
            autoinvoke: None,
            path: "skill://report/SKILL.md".into(),
            content: report_content(input),
        },
    );
    if flag_enabled(&input.entries, "codemode_agents") {
        add(
            &mut skills,
            SkillInfo {
                id: "codemode-agents".into(),
                name: "Code Mode agents".into(),
                description: Some(CODEMODE_DESCRIPTION.into()),
                autoinvoke: None,
                path: "skill://codemode-agents/SKILL.md".into(),
                content: CODEMODE_SKILL.into(),
            },
        );
    }
    let mut skills = apply_skill_transforms(skills, external_ops);
    if !include_post {
        return skills.into_values().collect();
    }

    add(
        &mut skills,
        SkillInfo {
            id: "browser".into(),
            name: "Browser".into(),
            description: Some(BROWSER_DESCRIPTION.into()),
            autoinvoke: None,
            path: "skill://browser/SKILL.md".into(),
            content: BROWSER_SKILL.into(),
        },
    );

    // Compatibility (.claude / .agents) skills register before config skills in the
    // TS plugin order (CompatibilityPlugin ahead of ConfigSkillPlugin), so they take
    // the earlier positions; a config skill with the same id later wins the value.
    if !claude_disabled() {
        let mut loaded: IndexMap<String, SkillInfo> = IndexMap::new();
        for root in compatibility_roots(input) {
            let directory = root.join("skills");
            let Ok(resolved) = tokio::fs::canonicalize(&directory).await else { continue };
            for skill in load_skills_from(&resolved).await {
                loaded.insert(skill.id.as_str().to_owned(), skill);
            }
        }
        for skill in loaded.into_values() {
            add(&mut skills, skill);
        }
    }

    // Config skill sources in resolve order: directory entries' skill/ + skills/,
    // then each document's `skills` items (remote URL sources are not pulled here).
    // A later source with the same id wins but keeps the first position.
    let mut sources: Vec<PathBuf> = Vec::new();
    for directory in directories(&input.entries) {
        sources.push(Path::new(&directory).join("skill"));
        sources.push(Path::new(&directory).join("skills"));
    }
    for doc in documents(&input.entries) {
        if let Some(items) = &doc.skills {
            for item in items {
                if is_http_url(item) {
                    continue;
                }
                let expanded = match item.strip_prefix("~/") {
                    Some(rest) => Path::new(&input.home).join(rest),
                    None => PathBuf::from(item),
                };
                let path = if expanded.is_absolute() {
                    expanded.to_string_lossy().into_owned()
                } else {
                    Flavor::Posix.resolve(&[&input.root, &expanded.to_string_lossy()])
                };
                sources.push(PathBuf::from(path));
            }
        }
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    for source in sources {
        if seen.contains(&source) {
            continue;
        }
        seen.push(source.clone());
        for skill in load_skills_from(&source).await {
            add(&mut skills, skill);
        }
    }

    // MCP skills (TS `opencode.mcp.skill`): served entries register as
    // `<server>:<name>`; content is read verified on demand by `skill_file`.
    if let Some(mcp_skills) = super::mcp::skills_snapshot() {
        for (server, entry) in mcp_skills {
            let Some((id, name, description)) = mcp_skill_identity(&server, &entry) else { continue };
            if skills.contains_key(&id) {
                continue;
            }
            let uri = entry.get("uri").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            skills.insert(
                id.clone(),
                SkillInfo {
                    id: id.clone().into(),
                    name: name.into(),
                    description: Some(description),
                    autoinvoke: None,
                    path: uri.as_str().into(),
                    content: String::new(),
                },
            );
        }
    }

    skills.into_values().collect()
}

fn apply_skill_transforms(
    mut skills: IndexMap<String, SkillInfo>,
    ops: Vec<super::pluginexec::SkillTransformOp>,
) -> IndexMap<String, SkillInfo> {
    for op in ops {
        match op {
            super::pluginexec::SkillTransformOp::Set(skill) => {
                skills.insert(skill.id.as_str().to_owned(), skill);
            }
            super::pluginexec::SkillTransformOp::Remove(id) => {
                skills.shift_remove(&id);
            }
            super::pluginexec::SkillTransformOp::MoveToEnd(id) => {
                if let Some(skill) = skills.shift_remove(&id) {
                    skills.insert(id, skill);
                }
            }
        }
    }
    skills
}

/// TS `parseEntry` + `ids` (simplified disambiguation): `(id, name, description)`
/// for a servable MCP skill entry, `None` for `dynamic` / no listed `SKILL.md`.
// TS registers `name = id` (`Skill.Name.make(id)`), so the second element duplicates the id.
fn mcp_skill_identity(server: &str, entry: &serde_json::Value) -> Option<(String, String, String)> {
    let uri = entry.get("uri")?.as_str()?;
    let resources = entry.get("resources")?;
    if resources.as_str() == Some("dynamic") {
        return None;
    }
    let items = resources.as_array()?;
    let root = uri.rsplit_once('/').map(|(head, _)| format!("{head}/")).unwrap_or_default();
    let has_manifest = items.iter().any(|item| {
        item.get("uri").and_then(serde_json::Value::as_str) == Some(uri)
            || item
                .get("uri")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|u| u == format!("{root}SKILL.md").as_str())
    });
    if !has_manifest {
        return None;
    }
    let frontmatter = entry.get("frontmatter")?;
    let name = frontmatter.get("name")?.as_str()?.to_owned();
    let description = frontmatter.get("description")?.as_str()?.to_owned();
    let label = server.replace('/', "%2F").replace('\\', "%5C");
    let id = format!("{label}:{name}");
    Some((id.clone(), id, description))
}

fn compatibility_roots(input: &Input) -> Vec<PathBuf> {
    // Mirrors ConfigDiscovery: the global `~/.claude` / `~/.agents` roots first, then
    // each ancestor's same-named directory nearest-first. Project config being off
    // removes the project walk but keeps the global roots.
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(paths) = &input.paths {
        roots.push(paths.home.join(".claude"));
        roots.push(paths.home.join(".agents"));
    }
    if !project_config_disabled() {
        let mut ancestors: Vec<PathBuf> = Path::new(&input.root).ancestors().map(Path::to_path_buf).collect();
        ancestors.reverse();
        for ancestor in ancestors {
            for name in [".claude", ".agents"] {
                let candidate = ancestor.join(name);
                if candidate.is_dir() && !roots.contains(&candidate) {
                    roots.push(candidate);
                }
            }
        }
    }
    roots
}

fn is_http_url(item: &str) -> bool {
    match opencode_api_types::js::parse_url(item) {
        Ok(url) => matches!(url.scheme(), "http" | "https"),
        Err(_) => false,
    }
}

fn replace_api_section(content: &str, replacement: &str) -> String {
    let Some(start) = content.find("## [API]") else { return content.to_owned() };
    let Some(end) = content[start..].find("## [Client]").map(|offset| start + offset) else {
        return content.to_owned();
    };
    format!("{}{}\n{}", &content[..start], replacement, &content[end..])
}

fn report_content(input: &Input) -> String {
    let mut plugins: Vec<String> = Vec::new();
    for doc in documents(&input.entries) {
        if let Some(items) = &doc.plugins {
            for item in items {
                match item {
                    opencode_api_types::ConfigEntryDocumentInfoPluginsItem::String(name) => plugins.push(name.clone()),
                    opencode_api_types::ConfigEntryDocumentInfoPluginsItem::Object(object) => {
                        plugins.push(object.package.clone())
                    }
                    opencode_api_types::ConfigEntryDocumentInfoPluginsItem::Unknown(_) => {}
                }
            }
        }
    }
    plugins.sort();
    let terminal = {
        let parts: Vec<String> = ["TERM_PROGRAM", "TERM", "COLORTERM"]
            .iter()
            .filter_map(|name| {
                std::env::var(name).ok().filter(|value| !value.is_empty()).map(|value| format!("{name}={value}"))
            })
            .collect();
        if parts.is_empty() {
            "Unavailable: terminal environment variables are not set".to_owned()
        } else {
            parts.join(", ")
        }
    };
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("ComSpec").ok().filter(|value| !value.is_empty()))
        .or_else(|| std::env::var("COMSPEC").ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "Unavailable: shell environment variable is not set".to_owned());
    let os_line = os_description();
    let log_dir = input.paths.as_ref().map(|paths| paths.log.to_string_lossy().into_owned()).unwrap_or_default();
    let plugins_line = if plugins.is_empty() { "None found in config".to_owned() } else { plugins.join(", ") };
    [
        REPORT_SKILL,
        "",
        "## Runtime Diagnostics Snapshot",
        "",
        "These values were captured when the built-in report skill was registered. Verify them before publishing.",
        "",
        &format!("- opencode version: {}", crate::help::VERSION),
        "- install/channel: local",
        &format!("- OS: {os_line}"),
        &format!("- Terminal: {terminal}"),
        &format!("- Shell: {shell}"),
        &format!("- Active plugins: {plugins_line}"),
        &format!("- Log directory: {log_dir}"),
    ]
    .join("\n")
}

fn os_description() -> String {
    #[cfg(windows)]
    {
        // Node os.type()/arch() equivalents on Windows (no uname there).
        let sysname = std::env::var("OS").unwrap_or_else(|_| "Windows_NT".to_owned());
        let machine_raw = std::env::var("PROCESSOR_ARCHITECTURE").unwrap_or_default();
        let machine = if machine_raw == "AMD64" { "x64".to_owned() } else { machine_raw };
        return format!("{sysname} (win32 {machine})");
    }
    #[cfg(not(windows))]
    {
        let uname = rustix::system::uname();
        let sysname = uname.sysname().to_string_lossy().into_owned();
        let release = uname.release().to_string_lossy().into_owned();
        // Node os.arch() spells x86_64 as "x64".
        let machine_raw = uname.machine().to_string_lossy().into_owned();
        let machine = if machine_raw == "x86_64" { "x64".to_owned() } else { machine_raw };
        let platform = if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(target_os = "windows") {
            "win32"
        } else {
            "linux"
        };
        format!("{sysname} {release} ({platform} {machine})")
    }
}

async fn load_skills_from(directory: &Path) -> Vec<SkillInfo> {
    let mut out = Vec::new();
    for filepath in scan_skills(directory).await {
        let Ok(content) = tokio::fs::read_to_string(&filepath).await else { continue };
        if let Some(skill) = parse_skill(directory, &filepath, &content) {
            out.push(skill);
        }
    }
    out
}

async fn scan_skills(root: &Path) -> Vec<PathBuf> {
    const MAX_DEPTH: usize = 6;
    let mut files = Vec::new();
    let mut queue: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut index = 0;
    while index < queue.len() {
        let (directory, depth) = queue[index].clone();
        index += 1;
        let mut children: Vec<(String, PathBuf, bool)> = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(&directory).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || ignored_directory(&name) {
                    continue;
                }
                let path = entry.path();
                let is_file = tokio::fs::metadata(&path).await.map(|meta| meta.is_file()).unwrap_or(false);
                let is_dir = tokio::fs::metadata(&path).await.map(|meta| meta.is_dir()).unwrap_or(false);
                if is_file {
                    children.push((name, path, true));
                } else if is_dir {
                    children.push((name, path, false));
                }
            }
        }
        if let Some(skill) = children.iter().find(|(name, _, is_file)| *is_file && name == "SKILL.md") {
            files.push(skill.1.clone());
            continue;
        }
        if depth == 0 {
            for (name, path, is_file) in &children {
                if *is_file && name.ends_with(".md") {
                    files.push(path.clone());
                }
            }
        }
        if depth < MAX_DEPTH {
            for (_, path, is_file) in children {
                if !is_file {
                    queue.push((path, depth + 1));
                }
            }
        }
    }
    files.sort();
    files
}

fn ignored_directory(name: &str) -> bool {
    matches!(name, "node_modules" | ".git" | ".venv" | "venv" | "__pycache__")
}

fn parse_skill(directory: &Path, filepath: &Path, content: &str) -> Option<SkillInfo> {
    let (data, body) = parse_frontmatter(content)?;
    let name_value = data.get("name").and_then(serde_json::Value::as_str);
    let description = data.get("description").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let file_name = filepath.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let id = if filepath.parent() == Some(directory) && file_name != "SKILL.md" {
        file_name.strip_suffix(".md").unwrap_or(file_name).to_owned()
    } else {
        filepath
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned()
    };
    let opencode_autoinvoke =
        data.get("metadata").and_then(|metadata| metadata.get("opencode/autoinvoke")).and_then(boolean_value);
    let disable = data.get("disable-model-invocation").and_then(boolean_value);
    let autoinvoke = opencode_autoinvoke.or_else(|| disable.map(|disabled| !disabled));
    Some(SkillInfo {
        id: id.clone().into(),
        name: name_value.unwrap_or(&id).to_owned().into(),
        description,
        autoinvoke,
        path: filepath.to_string_lossy().into_owned().into(),
        content: body.to_owned(),
    })
}

fn boolean_value(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(value) => Some(*value),
        serde_json::Value::Number(number) => {
            if number.as_f64() == Some(1.0) {
                Some(true)
            } else if number.as_f64() == Some(0.0) {
                Some(false)
            } else {
                None
            }
        }
        serde_json::Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Some(true),
            "false" | "no" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// References
// ---------------------------------------------------------------------------

fn references_for(input: &Input) -> Vec<ReferenceInfo> {
    references_for_parts(input, true, super::pluginexec::reference_transforms_for_root(&input.root))
}

/// Pre-config reference snapshot used to replay editor callbacks.
pub(super) async fn reference_base_for_root(root: &str, store: &Store) -> Vec<ReferenceInfo> {
    match input_for(None, Some(root), store, "reference lookup").await {
        Ok((_, input)) => references_for_parts(&input, false, Vec::new()),
        Err(_) => Vec::new(),
    }
}

/// Current external-plugin reference state, before post config entries.
pub(super) async fn reference_external_for_root(root: &str, store: &Store) -> Vec<ReferenceInfo> {
    match input_for(None, Some(root), store, "reference lookup").await {
        Ok((_, input)) => {
            let ops = super::pluginexec::reference_transforms_for_root(root);
            references_for_parts(&input, false, ops)
        }
        Err(_) => Vec::new(),
    }
}

fn references_for_parts(
    input: &Input,
    include_post: bool,
    external_ops: Vec<super::pluginexec::ReferenceTransformOp>,
) -> Vec<ReferenceInfo> {
    let mut references: IndexMap<String, ReferenceInfo> = IndexMap::new();
    if let Some(paths) = &input.paths
        && flag_enabled(&input.entries, "home_memory")
    {
        let directory = paths.data.join("files");
        let skills = paths.config.join("skills");
        let description = files_description(&directory, &skills);
        let files_path = directory.to_string_lossy().into_owned();
        references.insert(
            "files".into(),
            ReferenceInfo {
                name: "files".into(),
                path: files_path.clone().into(),
                description: Some(description),
                hidden: None,
                source: ReferenceSource::Local(ReferenceLocalSource { r#type: tag::Local, path: files_path.into() }),
            },
        );
    }
    let mut references = apply_reference_transforms(references, external_ops, input);
    if !include_post {
        return references.into_values().collect();
    }
    for entry in &input.entries {
        let ConfigEntry::Document(document) = entry else { continue };
        let directory = document
            .path
            .as_ref()
            .map(|path| {
                Path::new(path.as_str())
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_else(|| input.root.clone())
            })
            .unwrap_or_else(|| input.root.clone());
        let Some(defined) = &document.info.references else { continue };
        for (name, value) in defined {
            if !valid_alias(name) {
                continue;
            }
            if let Some(reference) = reference_from(name, value, &directory, &input.home, input.paths.as_ref()) {
                references.insert(name.clone(), reference);
            }
        }
    }
    references.into_values().collect()
}

fn apply_reference_transforms(
    mut references: IndexMap<String, ReferenceInfo>,
    ops: Vec<super::pluginexec::ReferenceTransformOp>,
    input: &Input,
) -> IndexMap<String, ReferenceInfo> {
    for op in ops {
        match op {
            super::pluginexec::ReferenceTransformOp::Set { name, source } => {
                if let Some(info) = reference_plugin_source(&name, &source, input) {
                    references.insert(name, info);
                } else {
                    references.shift_remove(&name);
                }
            }
            super::pluginexec::ReferenceTransformOp::Remove(name) => {
                references.shift_remove(&name);
            }
            super::pluginexec::ReferenceTransformOp::MoveToEnd(name) => {
                if let Some(info) = references.shift_remove(&name) {
                    references.insert(name, info);
                }
            }
        }
    }
    references
}

fn reference_plugin_source(name: &str, source: &serde_json::Value, input: &Input) -> Option<ReferenceInfo> {
    let description = source.get("description").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let hidden = source.get("hidden").and_then(serde_json::Value::as_bool);
    match source.get("type").and_then(serde_json::Value::as_str) {
        Some("local") => {
            let path = source.get("path").and_then(serde_json::Value::as_str)?;
            if !Path::new(path).is_absolute() {
                return None;
            }
            Some(ReferenceInfo {
                name: name.into(),
                path: path.into(),
                description,
                hidden,
                source: ReferenceSource::Local(ReferenceLocalSource { r#type: tag::Local, path: path.into() }),
            })
        }
        Some("git") => git_reference(
            name,
            source.get("repository").and_then(serde_json::Value::as_str)?,
            source.get("branch").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
            description,
            hidden,
            input.paths.as_ref(),
        ),
        _ => None,
    }
}

fn files_description(directory: &Path, skills: &Path) -> String {
    let directory = directory.to_string_lossy();
    let skills = skills.to_string_lossy();
    [
        "Your personal workspace for helping this user across all projects and sessions. It persists between conversations and nothing in it is loaded automatically, so look here before asking the user something they may have told you before, and before redoing work.".to_owned(),
        format!("- {directory}/memory: what you know about the user and want to remember: preferences, people, accounts, decisions, corrections they gave you. Notes that only apply to one project go in a folder per project, {directory}/memory/projects/<name>, named after the project. Rules every contributor should follow belong in the project's own AGENTS.md instead."),
        format!("- {directory}/docs: documents you write or manage for the user."),
        format!("- {directory}/scripts: reusable scripts you build for recurring tasks."),
        format!("- {skills}: skills you write for the user's recurring workflows, one per {skills}/<name>/SKILL.md in the standard SKILL.md format. They load automatically as available skills across sessions."),
        "Read, write, reorganize and delete anything in it whenever it helps. Keep files small and well named so grep finds them. Don't use it for throwaway scratch work.".into(),
    ]
    .join("\n")
}

fn valid_alias(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|c| c == '/' || c == '`' || c == ',' || c.is_whitespace())
}

fn reference_from(
    name: &str,
    value: &opencode_api_types::ConfigEntryDocumentInfoReferencesValue,
    directory: &str,
    home: &str,
    paths: Option<&Paths>,
) -> Option<ReferenceInfo> {
    use opencode_api_types::ConfigEntryDocumentInfoReferencesValue as Value;
    match value {
        Value::String(text) => {
            if text.starts_with('.') || text.starts_with('/') || text.starts_with('~') {
                let path = local_path(directory, home, text);
                Some(ReferenceInfo {
                    name: name.into(),
                    path: path.clone().into(),
                    description: None,
                    hidden: None,
                    source: ReferenceSource::Local(ReferenceLocalSource { r#type: tag::Local, path: path.into() }),
                })
            } else {
                git_reference(name, text, None, None, None, paths)
            }
        }
        Value::Object(object) => git_reference(
            name,
            &object.repository,
            object.branch.clone(),
            object.description.clone(),
            object.hidden,
            paths,
        ),
        Value::Object2(object) => {
            let path = local_path(directory, home, &object.path);
            Some(ReferenceInfo {
                name: name.into(),
                path: path.clone().into(),
                description: object.description.clone(),
                hidden: object.hidden,
                source: ReferenceSource::Local(ReferenceLocalSource { r#type: tag::Local, path: path.into() }),
            })
        }
        Value::Unknown(_) => None,
    }
}

fn local_path(directory: &str, home: &str, value: &str) -> String {
    if let Some(rest) = value.strip_prefix("~/") {
        return Flavor::Posix.join(&[home, rest]);
    }
    if Path::new(value).is_absolute() { value.to_owned() } else { Flavor::Posix.resolve(&[directory, value]) }
}

fn git_reference(
    name: &str,
    repository: &str,
    branch: Option<String>,
    description: Option<String>,
    hidden: Option<bool>,
    paths: Option<&Paths>,
) -> Option<ReferenceInfo> {
    let parsed = repository_parse(repository)?;
    if parsed.is_file {
        return None;
    }
    if let Some(branch_value) = &branch
        && !valid_branch(branch_value)
    {
        return None;
    }
    let paths = paths?;
    let mut path = paths.repos.clone();
    for part in parsed.host.split(':') {
        path.push(part);
    }
    for segment in &parsed.segments {
        path.push(segment);
    }
    let mut text = path.to_string_lossy().into_owned();
    if let Some(branch_value) = &branch {
        text = format!("{text}@{}", percent_encode(branch_value));
    }
    Some(ReferenceInfo {
        name: name.into(),
        path: text.clone().into(),
        description,
        hidden,
        source: ReferenceSource::Git(ReferenceGitSource {
            r#type: tag::Git,
            repository: repository.to_owned(),
            branch,
        }),
    })
}

fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '.' | '-'))
        && !branch.starts_with('-')
        && !branch.contains("..")
}

fn percent_encode(value: &str) -> String {
    // encodeURIComponent leaves A-Za-z0-9 - _ . ! ~ * ' ( ) untouched.
    let mut out = String::new();
    for byte in value.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

struct ParsedRepository {
    host: String,
    segments: Vec<String>,
    is_file: bool,
}

fn repository_parse(input: &str) -> Option<ParsedRepository> {
    let cleaned = normalize_repository(input);
    if cleaned.is_empty() {
        return None;
    }
    if let Some(rest) = cleaned.strip_prefix("github:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() == 2 && parts.iter().all(|part| !part.is_empty() && !part.chars().any(char::is_whitespace)) {
            return build_remote("github.com", parts.iter().map(|part| trim_git_suffix(part)).collect());
        }
        return None;
    }
    if !cleaned.contains("://") {
        // scp-like `[user@]host:path`; the host part may not contain `/`.
        if let Some((host, path)) = cleaned.split_once(':') {
            let host = host.rsplit('@').next().unwrap_or(host);
            let host_ok = !host.is_empty()
                && !host.contains('/')
                && !cleaned[..cleaned.find(':').unwrap_or(0)].contains(char::is_whitespace);
            if host_ok && !path.is_empty() {
                return build_remote(host, parts(path));
            }
        }
        let direct = parts(&cleaned);
        if direct.len() >= 2 && host_like(&direct[0]) {
            let host = direct[0].clone();
            return build_remote(&host, direct[1..].to_vec());
        }
        if direct.len() == 2 {
            return build_remote("github.com", direct);
        }
        return None;
    }
    let url = opencode_api_types::js::parse_url(&cleaned).ok()?;
    if url.scheme() == "file" {
        let segments: Vec<String> = url
            .path()
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| segment.strip_suffix(':').unwrap_or(segment).to_owned())
            .collect();
        if segments.is_empty() {
            return None;
        }
        return Some(ParsedRepository { host: "file".into(), segments, is_file: true });
    }
    let mut host = url.host_str()?.to_owned();
    if let Some(port) = url.port() {
        host.push(':');
        host.push_str(&port.to_string());
    }
    build_remote(&host, parts(url.path()))
}

fn normalize_repository(input: &str) -> String {
    let mut text = input.trim().to_owned();
    if let Some(rest) = text.strip_prefix("git+") {
        text = rest.to_owned();
    }
    if let Some(hash) = text.find('#') {
        text.truncate(hash);
    }
    while text.ends_with('/') {
        text.pop();
    }
    text
}

fn parts(input: &str) -> Vec<String> {
    input.split('/').map(|item: &str| trim_git_suffix(item.trim())).filter(|item: &String| !item.is_empty()).collect()
}

fn trim_git_suffix(input: &str) -> String {
    input.strip_suffix(".git").unwrap_or(input).to_owned()
}

fn host_like(input: &str) -> bool {
    input.contains('.') || input.contains(':') || input == "localhost"
}

fn safe_segment(input: &str) -> bool {
    input != "."
        && input != ".."
        && !input.contains(':')
        && !input.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\')
}

fn build_remote(host: &str, segments: Vec<String>) -> Option<ParsedRepository> {
    let segments: Vec<String> =
        segments.into_iter().map(|segment| trim_git_suffix(&segment)).filter(|segment| !segment.is_empty()).collect();
    let host_ok = !host.is_empty() && !host.starts_with('-') && host.split(':').all(safe_segment);
    if !host_ok || segments.is_empty() || segments.iter().any(|segment| !safe_segment(segment)) {
        return None;
    }
    Some(ParsedRepository { host: host.to_lowercase(), segments, is_file: false })
}

// The bundled models.dev catalog lives in `catalogs/assets/models-dev-snapshot.b64`
// and is decoded by `catalogs::models_dev`; see that module.

// ---------------------------------------------------------------------------
// Providers and models (bundled catalog + effective config overlays)
// ---------------------------------------------------------------------------

fn provider_available(input: &Input, provider: &ProviderInfo) -> bool {
    if provider.activation == ProviderInfoActivation::Disabled {
        return false;
    }
    if provider.activation == ProviderInfoActivation::Enabled {
        return true;
    }
    let id = provider.id.as_str();
    let integration_id = provider.integration_id.as_ref().map(|value| value.as_str()).unwrap_or(id);
    if input.credentialed_integrations.contains(integration_id) {
        return true;
    }
    if has_env_connection(input, id) || has_config_connection(input, id) {
        return true;
    }
    provider.integration_id.is_none() && !has_integration(input, id)
}

fn catalog_environment(provider_id: &str) -> Vec<String> {
    catalog_environments().get(provider_id).cloned().unwrap_or_default()
}

fn has_env_connection(input: &Input, provider_id: &str) -> bool {
    let mut names: Vec<String> = catalog_environment(provider_id);
    for doc in documents(&input.entries) {
        if let Some(defined) = &doc.providers
            && let Some(item) = defined.get(provider_id)
            && let Some(env) = &item.env
        {
            for name in env {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
    }
    names.iter().any(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()))
}

fn has_config_connection(input: &Input, provider_id: &str) -> bool {
    documents(&input.entries).iter().any(|doc| {
        doc.providers
            .as_ref()
            .and_then(|providers| providers.get(provider_id))
            .and_then(|item| item.settings.as_ref())
            .and_then(|settings| settings.extra.get("apiKey"))
            .and_then(|value| value.as_ref())
            .and_then(|value| value.as_str())
            .is_some_and(|key| !key.is_empty())
    })
}

fn has_integration(input: &Input, provider_id: &str) -> bool {
    !catalog_environment(provider_id).is_empty()
        || documents(&input.entries)
            .iter()
            .any(|doc| doc.providers.as_ref().is_some_and(|providers| providers.contains_key(provider_id)))
}

/// Stored-credential state for the catalog fold (TS `integrations.list()`
/// connections + `storedCredential(ctx, "openai")`): which integrations
/// have any saved credential, and whether the active `openai` OAuth
/// credential is a ChatGPT sign-in (`chatgpt-*` methods). Reads stored
/// values, never refreshes.
async fn credential_state(
    store: &Store,
) -> (Option<String>, std::collections::HashSet<String>, Option<std::collections::HashMap<String, Vec<String>>>, bool) {
    let Ok(credentials) = store.credential_all().await else {
        return (None, std::collections::HashSet::new(), None, false);
    };
    let mut integrations = std::collections::HashSet::new();
    let mut chatgpt_account_id = None;
    let mut sharing_access: Option<String> = None;
    let mut google_plan_signed_in = false;
    for entry in &credentials {
        integrations.insert(entry.integration_id.as_str().to_owned());
        if entry.integration_id.as_str() == "google-ai-plan"
            && entry.active
            && entry.value.method_id() == Some("google")
        {
            google_plan_signed_in = true;
        }
        if entry.integration_id.as_str() == "openai"
            && entry.active
            && let opencode_api_types::CredentialValue::Oauth(oauth) = &entry.value
            && matches!(oauth.method_id.as_str(), "chatgpt-browser" | "chatgpt-headless" | "chatgpt-token-sharing")
        {
            chatgpt_account_id = oauth
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("accountID"))
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned)
                .or(Some(String::new()));
            if oauth.method_id.as_str() == "chatgpt-token-sharing" && !oauth.access.is_empty() {
                sharing_access = Some(oauth.access.clone());
            }
        }
    }
    let live_account_models = match &sharing_access {
        Some(access) => fetch_openai_live_models(access).await,
        None => None,
    };
    (chatgpt_account_id, integrations, live_account_models, google_plan_signed_in)
}

/// TS `google-ai-plan` plugin transform: with a plan sign-in, seed the
/// five plan models from the catalog `google` provider (Hydrogen
/// first, plan display names, zero cost, interactions package,
/// `thinkingSummaries: "auto"`). Absent catalog entries are skipped.
fn apply_google_ai_plan_seed(input: &Input, models: &mut Vec<ModelInfo>, seen: &mut HashMap<(String, String), usize>) {
    if !input.google_plan_signed_in {
        return;
    }
    const PLAN_MODELS: [(&str, &str); 5] = [
        ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
        ("gemini-4-neon", "Gemini 4 Neon"),
        ("gemini-4-carbon", "Gemini 4 Carbon"),
        ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
        ("gemini-flash-lite-latest", "Gemini Flash-Lite Latest"),
    ];
    for (id, display) in PLAN_MODELS {
        if seen.contains_key(&("google-ai-plan".to_owned(), id.to_owned())) {
            continue;
        }
        let Some(base) = models.iter().find(|model| model.provider_id.as_str() == "google" && model.id == id).cloned()
        else {
            continue;
        };
        let mut model = base;
        model.provider_id = "google-ai-plan".into();
        model.name = display.to_owned();
        model.package = Some("@opencode/ai/providers/google/interactions".into());
        model.cost.clear();
        let mut settings = model.settings.unwrap_or_default();
        settings.extra.insert("thinkingSummaries".into(), serde_json::json!("auto"));
        model.settings = Some(settings);
        seen.insert(("google-ai-plan".to_owned(), id.to_owned()), models.len());
        models.push(model);
    }
}

/// TS `OpenAISubscriptionModels.live()` fetch (token-sharing only):
/// `GET {resource}/models` with the account bearer token, keeping
/// `visibility == "list" && supported_in_api` models mapped to their
/// sorted service-tier ids. Cached per access token for the process
/// (TS `SharedCache`); failures/empty payloads yield `None` so callers
/// fall back to the models.dev list. 15s timeout like TS.
async fn fetch_openai_live_models(access: &str) -> Option<std::collections::HashMap<String, Vec<String>>> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::collections::HashMap<String, Vec<String>>>>,
    > = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|guard| guard.get(access).cloned()) {
        return Some(hit);
    }
    let resource = std::env::var("OPENCODE_OPENAI_RESOURCE_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let url = format!("{}/models", resource.trim_end_matches('/'));
    let client = opencode_ai::ReqwestTransport::fresh_client();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        client
            .get(&url)
            .header("authorization", format!("Bearer {access}"))
            .header("accept", "application/json")
            .send(),
    )
    .await
    .ok()?
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let text = response.text().await.ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let mut models = std::collections::HashMap::new();
    for item in value.get("models").and_then(serde_json::Value::as_array)? {
        if item.get("visibility").and_then(serde_json::Value::as_str) != Some("list")
            || item.get("supported_in_api").and_then(serde_json::Value::as_bool) != Some(true)
        {
            continue;
        }
        let Some(slug) = item.get("slug").and_then(serde_json::Value::as_str) else { continue };
        let mut tiers: Vec<String> = item
            .get("service_tiers")
            .and_then(serde_json::Value::as_array)
            .map(|tiers| {
                tiers
                    .iter()
                    .filter_map(|tier| tier.get("id").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        tiers.sort();
        models.insert(slug.to_owned(), tiers);
    }
    if models.is_empty() {
        return None;
    }
    if let Ok(mut guard) = cache.lock() {
        guard.insert(access.to_owned(), models.clone());
    }
    Some(models)
}

/// TS `OpenAISubscriptionModels.allowed()`: base model must be listed;
/// a speed suffix (`-fast`/`-ultrafast`) only when the account offers
/// that tier (`priority`/`ultrafast`) for the base.
fn openai_live_allowed(listed: &std::collections::HashMap<String, Vec<String>>, model: &ModelInfo) -> bool {
    let base = if model.model_id.is_empty() { model.id.as_str() } else { model.model_id.as_str() };
    let Some(tiers) = listed.get(base) else { return false };
    if model.id == base {
        return true;
    }
    let Some(suffix) = model.id.strip_prefix(&format!("{base}-")) else { return false };
    let tier = match suffix {
        "fast" => "priority",
        "ultrafast" => "ultrafast",
        _ => return false,
    };
    tiers.iter().any(|offered| offered == tier)
}

/// TS `openai.ts` model transform + `openai-context-caps.ts`, applied
/// to every `openai` model when a ChatGPT sign-in is active: plan-list
/// membership (or the regex fallback) zeroes cost and hides the rest,
/// and larger input windows cap at the ChatGPT plan sizes.
fn apply_openai_chatgpt_transform(input: &Input, models: &mut [ModelInfo]) {
    if input.chatgpt_account_id.is_none() {
        return;
    }
    let plan = models_dev::subscription_ids("openai", "openai-codex").filter(|ids| !ids.is_empty());
    for model in models.iter_mut().filter(|model| model.provider_id.as_str() == "openai") {
        if let Some(listed) = &input.live_account_models {
            // TS live account list decides (token-sharing sign-ins).
            if openai_live_allowed(listed, model) {
                model.cost.clear();
            } else {
                model.enabled = false;
            }
        } else if let Some(plan_ids) = &plan {
            if plan_ids.contains(&model.id) {
                model.cost.clear();
            } else {
                model.enabled = false;
            }
        } else {
            apply_openai_chatgpt_fallback(model);
        }
        // Context caps run independently of the plan list (separate TS plugin).
        let cap = openai_context_cap(&model.model_id);
        if model.limit.input.unwrap_or(model.limit.context) > cap {
            model.limit.input = Some(cap);
            model.limit.context = cap + model.limit.output;
        }
    }
}

fn apply_openai_chatgpt_fallback(model: &mut ModelInfo) {
    let pro_mode = model
        .body
        .as_ref()
        .and_then(|body| body.get("reasoning"))
        .and_then(|reasoning| reasoning.get("mode"))
        .and_then(serde_json::Value::as_str)
        == Some("pro");
    if pro_mode {
        model.enabled = false;
        return;
    }
    if model.r#type.as_deref() == Some("image") {
        if model.model_id == "gpt-image-2" {
            model.cost.clear();
        } else {
            model.enabled = false;
        }
        return;
    }
    if model.model_id == "gpt-5.6" || !openai_codex_eligible(&model.model_id) {
        model.enabled = false;
        return;
    }
    model.cost.clear();
}

/// TS fallback eligibility: `gpt-<major>[.<minor>]` with major > 5, or
/// 5.x with minor > 5 (`gpt-5.6` itself is disallowed by the plugin).
fn openai_codex_eligible(api_id: &str) -> bool {
    let Some((major, minor)) = parse_gpt_version(api_id) else { return false };
    major > 5 || (major == 5 && minor > 5)
}

fn parse_gpt_version(api_id: &str) -> Option<(i64, i64)> {
    let rest = api_id.strip_prefix("gpt-")?;
    let digits = rest.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let major: i64 = rest[..digits].parse().ok()?;
    let minor = if rest[digits..].starts_with('.') {
        let tail = &rest[digits + 1..];
        let count = tail.chars().take_while(|ch| ch.is_ascii_digit()).count();
        if count == 0 { 0 } else { tail[..count].parse().unwrap_or(0) }
    } else {
        0
    };
    Some((major, minor))
}

/// TS `cap()` from `openai-context-caps.ts`: 272k legacy, 500k current.
fn openai_context_cap(api_id: &str) -> i64 {
    const LEGACY_INPUT: i64 = 272_000;
    const CURRENT_INPUT: i64 = 500_000;
    if api_id.contains("-astra") {
        return LEGACY_INPUT;
    }
    match parse_gpt_version(api_id) {
        Some((major, minor)) if major > 6 || (major == 6 && minor >= 1) => CURRENT_INPUT,
        Some(_) => LEGACY_INPUT,
        None => CURRENT_INPUT,
    }
}

fn available_providers(input: &Input, providers: Vec<ProviderInfo>) -> Vec<ProviderInfo> {
    providers.into_iter().filter(|provider| provider_available(input, provider)).collect()
}

fn providers_for(input: &Input) -> Vec<ProviderInfo> {
    let mut providers: IndexMap<String, ProviderInfo> = IndexMap::new();
    // The bundled models.dev catalog registers first (the ModelsDev plugin runs ahead
    // of ProviderPlugins); the `opencode` provider plugin then enables it. Config
    // overlays apply afterwards in the fold below.
    for provider in catalog_providers(input) {
        providers.insert(provider.id.as_str().to_owned(), provider);
    }
    // TS `google-ai-plan` plugin registers its provider (interactions
    // package, per-user-quota base) ahead of the plan-model seed.
    if input.google_plan_signed_in && !providers.contains_key("google-ai-plan") {
        let mut settings = opencode_api_types::ProviderSettings::default();
        settings.extra.insert("baseURL".into(), serde_json::json!("https://generativelanguage.googleapis.com/v1beta"));
        settings.extra.insert("headerTimeout".into(), serde_json::json!(3_600_000));
        settings.extra.insert("chunkTimeout".into(), serde_json::json!(3_600_000));
        providers.insert(
            "google-ai-plan".to_owned(),
            ProviderInfo {
                id: "google-ai-plan".into(),
                canonical: None,
                integration_id: Some("google-ai-plan".into()),
                name: "Google AI Ultra plan".into(),
                activation: ProviderInfoActivation::Enabled,
                package: "@opencode/ai/providers/google/interactions".into(),
                compatibility: None,
                settings: Some(settings),
                headers: None,
                body: None,
                experimental: None,
            },
        );
    }
    if let Some(entry) = providers.get_mut("opencode")
        && !free_models_disabled()
    {
        entry.activation = ProviderInfoActivation::Enabled;
        let mut settings = entry.settings.clone().unwrap_or_default();
        // TS serializes this provider's settings with `apiKey` first (the
        // snapshot's `baseURL` follows): a fresh key goes to the front, an
        // existing one keeps its position like the TS spread.
        if settings.extra.contains_key("apiKey") {
            settings.extra.insert("apiKey".into(), serde_json::json!("public"));
        } else {
            settings.extra.shift_insert(0, "apiKey".into(), serde_json::json!("public"));
        }
        entry.settings = Some(settings);
    }
    for doc in documents(&input.entries) {
        let Some(defined) = &doc.providers else { continue };
        for (id, item) in defined {
            let entry = providers.entry(id.clone()).or_insert_with(|| ProviderInfo {
                id: id.clone().into(),
                canonical: None,
                integration_id: None,
                name: id.clone(),
                activation: ProviderInfoActivation::Enabled,
                package: String::new(),
                compatibility: None,
                settings: None,
                headers: None,
                body: None,
                experimental: None,
            });
            if let Some(canonical) = &item.canonical {
                entry.canonical = Some(canonical.clone());
            }
            if let Some(name) = &item.name
                && !name.is_empty()
            {
                entry.name = name.clone();
            }
            if let Some(package) = &item.package {
                entry.package = package_name(package);
            }
            if let Some(compatibility) = &item.compatibility {
                entry.compatibility = Some(merge_compat(entry.compatibility.clone(), compatibility));
            }
            if let Some(settings) = &item.settings {
                entry.settings = Some(merge_provider_settings(entry.settings.clone(), settings));
            }
            if let Some(headers) = &item.headers {
                entry.headers = merge_headers(entry.headers.clone(), headers);
            }
            if let Some(body) = &item.body {
                entry.body = Some(merge_overlay(entry.body.clone(), body));
            }
            if let Some(identity) = &item.identity {
                let mut experimental = entry.experimental.take().unwrap_or_default();
                experimental.identity = Some(identity.clone());
                entry.experimental = Some(experimental);
            }
        }
    }
    // TS `openai.ts` provider transform: websocket transport by default;
    // with a ChatGPT sign-in, Codex base URL + zstd (unless the user
    // configured a baseURL) and the Codex headers.
    if let Some(entry) = providers.get_mut("openai") {
        let mut settings = entry.settings.clone().unwrap_or_default();
        if settings.transport.is_none() {
            settings.transport = Some(opencode_api_types::ProviderTransport::Websocket);
        }
        let configured_base_url = documents(&input.entries).iter().rev().find_map(|doc| {
            doc.providers
                .as_ref()
                .and_then(|providers| providers.get("openai"))
                .and_then(|item| item.settings.as_ref().and_then(|settings| settings.extra.get("baseURL")).cloned())
        });
        if let Some(account_id) = &input.chatgpt_account_id {
            settings.extra.insert("baseURL".into(), serde_json::json!("https://chatgpt.com/backend-api/codex"));
            if configured_base_url.is_none() && settings.encoding.is_none() {
                settings.encoding = Some(opencode_api_types::ProviderEncoding::Zstd);
            }
            let mut headers = entry.headers.clone().unwrap_or_default();
            headers.insert("originator".into(), "opencode".into());
            headers.insert("x-codex-beta-features".into(), "remote_compaction_v2".into());
            if !account_id.is_empty() {
                headers.insert("chatgpt-account-id".into(), account_id.clone());
            }
            entry.headers = Some(headers);
        }
        entry.settings = Some(settings);
    }
    // TS local-provider transforms run last: a discovered inventory replaces the
    // provider's name/package/settings wholesale (its models are swapped in
    // `models_for`), and the provider only exists when discovery returned models.
    for found in &input.local {
        if found.models.is_empty() {
            continue;
        }
        let entry = providers.entry(found.id.clone()).or_insert_with(|| ProviderInfo {
            id: found.id.clone().into(),
            canonical: None,
            integration_id: None,
            name: found.name.clone(),
            activation: ProviderInfoActivation::Enabled,
            package: String::new(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            experimental: None,
        });
        entry.name = found.name.clone();
        entry.activation = ProviderInfoActivation::Enabled;
        entry.package = "@opencode/ai/providers/openai-compatible".to_owned();
        let mut settings = ProviderSettings::default();
        settings.extra.shift_insert(0, "apiKey".into(), serde_json::json!(found.api_key.as_deref().unwrap_or("")));
        settings.extra.insert("baseURL".into(), serde_json::json!(found.base_url));
        settings.extra.insert("provider".into(), serde_json::json!(found.id.as_str()));
        entry.settings = Some(settings);
        entry.integration_id = None;
    }
    providers.into_values().collect()
}

fn package_name(value: &str) -> String {
    let replaced = match value.strip_prefix("@opencode-ai/ai/") {
        Some(rest) => format!("@opencode/{rest}"),
        None => value.to_owned(),
    };
    match replaced.strip_prefix("aisdk:") {
        Some(rest) => rest.to_owned(),
        None => replaced,
    }
}

fn models_for(input: &Input) -> Vec<ModelInfo> {
    let providers: HashMap<String, ProviderInfo> =
        providers_for(input).into_iter().map(|provider| (provider.id.as_str().to_owned(), provider)).collect();
    let mut models: Vec<ModelInfo> = Vec::new();
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    // Bundled catalog models seed the fold; config overlays then apply per document,
    // with aliased (`modelID`) configs inheriting the catalog base they name.
    for model in catalog_models(input) {
        seen.insert((model.provider_id.as_str().to_owned(), model.id.clone()), models.len());
        models.push(model);
    }
    for doc in documents(&input.entries) {
        let Some(defined) = &doc.providers else { continue };
        for (provider_id, item) in defined {
            let Some(defined_models) = &item.models else { continue };
            let provider_package = providers
                .get(provider_id)
                .and_then(|provider| if provider.package.is_empty() { None } else { Some(provider.package.clone()) });
            for (id, config) in defined_models {
                let key = (provider_id.clone(), id.clone());
                if let Some(index) = seen.get(&key).copied() {
                    apply_model_config(&mut models[index], item, config, provider_package.as_deref());
                } else {
                    seen.insert(key, models.len());
                    let base_id = config.model_id.clone().unwrap_or_else(|| id.clone());
                    let mut model = models
                        .iter()
                        .find(|model| model.provider_id.as_str() == provider_id && model.id == base_id)
                        .cloned()
                        .unwrap_or_else(|| default_model_info(provider_id, id));
                    model.id = id.clone();
                    apply_model_config(&mut model, item, config, provider_package.as_deref());
                    models.push(model);
                }
            }
        }
    }
    // TS `google-ai-plan` transform seeds plan models after config overlays.
    apply_google_ai_plan_seed(input, &mut models, &mut seen);
    // TS local-provider transforms replace the provider's whole model map with the
    // discovered inventory (catalog/config models of that provider go away).
    for found in &input.local {
        if found.models.is_empty() {
            continue;
        }
        models.retain(|model| model.provider_id.as_str() != found.id);
        for spec in &found.models {
            let mut model = default_model_info(&found.id, &spec.id);
            if let Some(name) = &spec.name {
                model.name = name.clone();
            }
            if let Some(family) = &spec.family {
                model.family = Some(family.clone());
            }
            model.capabilities.tools = spec.tools.unwrap_or(false);
            model.capabilities.input =
                if spec.vision.unwrap_or(false) { vec!["text".into(), "image".into()] } else { vec!["text".into()] };
            model.capabilities.output = vec!["text".into()];
            if let Some(context) = spec.context
                && context > 0
            {
                model.limit.context = context;
            }
            if spec.decision {
                model.r#type = Some("decision".into());
                model.package = Some("@opencode/ai/providers/openai-compatible/decisions".into());
                model.capabilities.output = vec!["decision".into()];
            }
            models.push(model);
        }
    }
    let disable_free = free_models_disabled();
    for model in &mut models {
        if let Some(provider) = providers.get(model.provider_id.as_str()) {
            merge_provider_into_model(model, provider);
        }
        // Signed out, only free OpenCode models stay enabled.
        if disable_free
            && model.enabled
            && matches!(model.provider_id.as_str(), "opencode" | "opencode-go")
            && model.cost.iter().any(|cost| cost.input > 0.0)
        {
            model.enabled = false;
        }
        if model.provider_id.as_str() == "opencode"
            && !has_opencode_key(input)
            && model.cost.iter().any(|cost| cost.input > 0.0)
        {
            model.enabled = false;
        }
    }
    // TS `openai.ts` + `openai-context-caps.ts` transforms (ChatGPT sign-in).
    apply_openai_chatgpt_transform(input, &mut models);
    // TS Model.available only lists models of available providers (Provider.available);
    // unavailable providers' models are reachable only by exact lookup, not listing.
    let available_ids: std::collections::HashSet<String> = available_providers(input, providers_for(input))
        .into_iter()
        .map(|provider| provider.id.as_str().to_owned())
        .collect();
    models.retain(|model| available_ids.contains(model.provider_id.as_str()));
    // TS Model.all sorts by release date descending; available chat models keep it.
    models.sort_by(|a, b| b.time.released.partial_cmp(&a.time.released).unwrap_or(std::cmp::Ordering::Equal));
    // Signed out, only free OpenCode models are enabled: keep the preferred free models
    // ahead of the rest so the derived default is stable (TS `preferFree`).
    let enabled: Vec<ModelInfo> = models.iter().filter(|model| model.enabled).cloned().collect();
    let free_only = !enabled.is_empty()
        && enabled
            .iter()
            .all(|model| model.provider_id.as_str() == "opencode" && !model.cost.iter().any(|cost| cost.input > 0.0));
    if free_only {
        const PREFERRED_FREE: [&str; 3] = ["big-pickle", "deepseek-v4.1-flash-free", "muse-spark-1.3-contributor-free"];
        let mut picks: Vec<ModelInfo> = Vec::new();
        for id in PREFERRED_FREE {
            if let Some(model) = enabled.iter().find(|model| model.id == id) {
                picks.push(model.clone());
            }
        }
        let rest: Vec<ModelInfo> =
            enabled.iter().filter(|model| !picks.iter().any(|pick| pick.id == model.id)).cloned().collect();
        let mut reordered: Vec<ModelInfo> = picks;
        reordered.extend(rest);
        // Disabled models (none in the free-only pass) keep their relative order at the end.
        reordered.extend(models.iter().filter(|model| !model.enabled).cloned());
        return reordered;
    }
    models
}

/// One discovered local provider (TS `createLocalProviderPlugin` transform
/// output): identity/settings plus the model specs its `model()` mapping made.
pub(super) struct LocalProvider {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) base_url: String,
    pub(super) api_key: Option<String>,
    pub(super) models: Vec<LocalModelSpec>,
}

/// TS `LocalModel` (the row a local plugin's `model()` returns).
pub(super) struct LocalModelSpec {
    pub(super) id: String,
    pub(super) name: Option<String>,
    pub(super) family: Option<String>,
    pub(super) tools: Option<bool>,
    pub(super) vision: Option<bool>,
    pub(super) context: Option<i64>,
    pub(super) decision: bool,
}

fn free_models_disabled() -> bool {
    truthy_env("OPENCODE_DISABLE_FREE_MODELS")
}

fn has_opencode_key(input: &Input) -> bool {
    if std::env::var("OPENCODE_API_KEY").is_ok_and(|value| !value.is_empty()) {
        return true;
    }
    documents(&input.entries).iter().any(|doc| {
        doc.providers
            .as_ref()
            .and_then(|providers| providers.get("opencode"))
            .and_then(|provider| provider.settings.as_ref())
            .is_some_and(|settings| {
                settings
                    .extra
                    .get("apiKey")
                    .and_then(|value| value.as_ref())
                    .and_then(|value| value.as_str())
                    .is_some_and(|key| !key.is_empty() && key != "public")
            })
    })
}

fn default_model_info(provider_id: &str, id: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        model_id: id.into(),
        provider_id: provider_id.into(),
        canonical: None,
        r#type: None,
        family: None,
        name: id.into(),
        compatibility: None,
        package: None,
        settings: None,
        headers: None,
        body: None,
        capabilities: ModelCapabilities {
            tools: true,
            freeform: None,
            input: vec!["text".into(), "image".into()],
            output: vec!["text".into()],
            temperature: None,
        },
        variants: Vec::new(),
        experimental: None,
        time: ModelInfoTime { released: 0.0 },
        cost: Vec::new(),
        status: ModelInfoStatus::Active,
        enabled: true,
        limit: ModelInfoLimit { context: 200_000, input: None, output: 32_000 },
    }
}

fn apply_model_config(
    model: &mut ModelInfo,
    provider_item: &opencode_api_types::ConfigEntryDocumentInfoProvidersValue,
    config: &opencode_api_types::ConfigEntryDocumentInfoProvidersValueModelsValue,
    provider_package: Option<&str>,
) {
    let had_variants = !model.variants.is_empty();
    if let Some(value) = &config.r#type {
        model.r#type = Some(value.clone());
    }
    if let Some(value) = &config.family {
        model.family = Some(value.clone());
    }
    if let Some(value) = &config.name
        && !value.is_empty()
    {
        model.name = value.clone();
    }
    if let Some(value) = &config.model_id {
        model.model_id = value.clone();
    }
    if let Some(value) = &config.release_date {
        model.time.released = parse_release_date(value);
    }
    if let Some(compatibility) = &config.compatibility {
        model.compatibility = Some(merge_model_compat(model.compatibility.clone(), compatibility));
    }
    if let Some(package) = &config.package {
        model.package = Some(package_name(package));
    }
    if let Some(settings) = &config.settings {
        model.settings = Some(merge_model_settings(model.settings.clone(), settings));
    }
    if let Some(headers) = &config.headers {
        model.headers = merge_headers(model.headers.clone(), headers);
    }
    if let Some(body) = &config.body {
        model.body = Some(merge_overlay(model.body.clone(), body));
    }
    if let Some(capabilities) = &config.capabilities {
        model.capabilities = merge_capabilities(capabilities, Some(model.capabilities.clone()));
    }
    if let Some(limit) = &config.limit {
        if let Some(context) = limit.context {
            model.limit.context = context;
        }
        if let Some(input) = limit.input {
            model.limit.input = Some(input);
        }
        if let Some(output) = limit.output {
            model.limit.output = output;
        }
    }
    let _ = provider_item;
    if let Some(reasoning) = config.capabilities.as_ref().and_then(|caps| caps.reasoning.clone()) {
        model.variants = resolve_reasoning_variants(model, provider_package, &reasoning);
    } else if config.variants.is_none() && !had_variants {
        model.variants = default_variants(model, provider_package);
    }
    if let Some(variants) = &config.variants {
        for variant in variants {
            let target = match model.variants.iter_mut().find(|existing| existing.id == variant.id) {
                Some(existing) => existing,
                None => {
                    model.variants.push(ModelVariant {
                        id: variant.id.clone(),
                        settings: None,
                        headers: None,
                        body: None,
                    });
                    model.variants.last_mut().expect("just pushed")
                }
            };
            if let Some(settings) = &variant.settings {
                target.settings = Some(merge_variant_settings(target.settings.clone(), settings));
            }
            if let Some(headers) = &variant.headers {
                target.headers = merge_headers(target.headers.clone(), headers);
            }
            if let Some(body) = &variant.body {
                target.body = Some(merge_overlay(target.body.clone(), body));
            }
        }
    }
    if let Some(cost) = &config.cost {
        model.cost = cost_entries(cost);
    }
    if let Some(disabled) = config.disabled {
        model.enabled = !disabled;
    }
}

/// TS Model.read merges each provider record under its models: canonical and package
/// inherit, compatibility spreads provider-first, and settings/headers/body deep-merge
/// with the model's own values winning. Applied once over the config-folded models.
fn merge_provider_into_model(model: &mut ModelInfo, provider: &ProviderInfo) {
    if model.canonical.is_none() {
        model.canonical = provider.canonical.clone();
    }
    if model.package.is_none() && !provider.package.is_empty() {
        model.package = Some(provider.package.clone());
    }
    if let Some(compat) = &provider.compatibility {
        let provider_json = serde_json::to_value(compat).unwrap_or(serde_json::Value::Null);
        let merged = match (&model.compatibility, &provider_json) {
            (Some(existing), serde_json::Value::Object(overlay)) => {
                let base = serde_json::to_value(existing).unwrap_or(serde_json::Value::Null);
                merge_json_values(&base, &serde_json::Value::Object(overlay.clone()))
            }
            _ => provider_json.clone(),
        };
        model.compatibility = serde_json::from_value(merged).ok();
    }
    if let Some(settings) = &provider.settings {
        let inherited = model_settings_of_provider(settings);
        model.settings = Some(merge_model_settings_typed(Some(inherited), model.settings.clone()));
    }
    if provider.headers.is_some() || model.headers.is_some() {
        model.headers = merge_headers(provider.headers.clone(), &model.headers.clone().unwrap_or_default());
    }
    if provider.body.is_some() || model.body.is_some() {
        model.body = Some(merge_overlay(provider.body.clone(), &model.body.clone().unwrap_or_default()));
    }
}

fn merge_json_values(base: &serde_json::Value, overlay: &serde_json::Value) -> serde_json::Value {
    match (base, overlay) {
        (serde_json::Value::Object(left), serde_json::Value::Object(right)) => {
            let mut merged: IndexMap<String, serde_json::Value> = left.clone().into_iter().collect();
            for (key, value) in right {
                match merged.get(key).cloned() {
                    Some(existing) => {
                        merged.insert(key.clone(), merge_json_values(&existing, value));
                    }
                    None => {
                        merged.insert(key.clone(), value.clone());
                    }
                }
            }
            serde_json::Value::Object(merged.into_iter().collect())
        }
        _ => overlay.clone(),
    }
}

fn merge_model_settings_typed(
    base: Option<opencode_api_types::ModelSettings>,
    overlay: Option<opencode_api_types::ModelSettings>,
) -> opencode_api_types::ModelSettings {
    let mut result = base.unwrap_or_default();
    if let Some(overlay) = overlay {
        if overlay.compaction.is_some() {
            result.compaction = overlay.compaction;
        }
        if overlay.cache.is_some() {
            result.cache = overlay.cache;
        }
        if overlay.encoding.is_some() {
            result.encoding = overlay.encoding;
        }
        result.extra = merge_overlay(Some(result.extra), &overlay.extra);
    }
    result
}

fn parse_release_date(value: &str) -> f64 {
    // Date.parse for ISO dates: YYYY-MM-DD is UTC midnight; a trailing time adds its
    // offset-less components as UTC (catalog dates are day-precision in practice).
    let bytes = value.as_bytes();
    let shaped = bytes.len() >= 10
        && bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && value[..4].chars().all(|c| c.is_ascii_digit())
        && value[5..7].chars().all(|c| c.is_ascii_digit())
        && value[8..10].chars().all(|c| c.is_ascii_digit());
    if !shaped {
        return f64::NAN;
    }
    let year: i64 = value[..4].parse().unwrap_or(0);
    let month: i64 = value[5..7].parse().unwrap_or(0);
    let day: i64 = value[8..10].parse().unwrap_or(0);
    let days = days_from_civil(year, month, day);
    let mut millis = days as f64 * 86_400_000.0;
    if value.len() > 10
        && let Ok(ms) = parse_time_of_day(&value[11..])
    {
        millis += ms as f64;
    }
    millis
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_time_of_day(time: &str) -> Result<i64, ()> {
    let mut parts = time.split(':');
    let hour: i64 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let minute: i64 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let mut millis = (hour * 3600 + minute * 60) * 1000;
    if let Some(seconds) = parts.next() {
        let second_text = seconds.split(['.', 'Z', '+', '-']).next().unwrap_or(seconds);
        let second: i64 = second_text.parse().map_err(|_| ())?;
        millis += second * 1000;
        if seconds.contains('.') {
            let fraction = seconds.split('.').nth(1).unwrap_or("");
            let digits: String = fraction.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let padded = format!("{digits:0<3}");
                millis += padded[..3.min(padded.len())].parse::<i64>().map_err(|_| ())?;
            }
        }
    }
    Ok(millis)
}

fn cost_entries(cost: &ConfigEntryDocumentInfoProvidersValueModelsValueCost) -> Vec<ModelCost> {
    use ConfigEntryDocumentInfoProvidersValueModelsValueCost as Cost;
    let objects: Vec<&opencode_api_types::ConfigEntryDocumentInfoProvidersValueModelsValueCostObject> = match cost {
        Cost::Object(object) => vec![object],
        Cost::Array(list) => list.iter().collect(),
        Cost::Unknown(_) => Vec::new(),
    };
    objects
        .into_iter()
        .map(|object| ModelCost {
            tier: object.tier.clone(),
            input: object.input,
            output: object.output,
            cache: ModelCostCache {
                read: object.cache.as_ref().and_then(|cache| cache.read).unwrap_or(0.0),
                write: object.cache.as_ref().and_then(|cache| cache.write).unwrap_or(0.0),
            },
        })
        .collect()
}

async fn default_model(input: &Input, store: &Store) -> Option<ModelInfo> {
    let models = models_for(input);
    let configured = latest(&input.entries, |info| info.model.clone());
    let available: Vec<ModelInfo> = models.into_iter().filter(|model| model.enabled && is_chat(model)).collect();
    if let Some(selection) = configured
        && let Some(reference) = model_ref(&selection)
        && let Some(model) = available
            .iter()
            .find(|model| model.provider_id.as_str() == reference.provider_id.as_str() && model.id == reference.id)
    {
        return Some(model.clone());
    }
    let recent = store.recent_session_model().await.ok().flatten();
    if let Some((provider_id, id)) = recent
        && let Some(model) = available.iter().find(|model| model.provider_id.as_str() == provider_id && model.id == id)
    {
        return Some(model.clone());
    }
    // TS `google-ai-plan` model transform: Gemini 4 Hydrogen is Google's
    // recommended default unless the user configured one (handled above).
    if let Some(model) =
        available.iter().find(|model| model.provider_id.as_str() == "google-ai-plan" && model.id == "gemini-4-hydrogen")
    {
        return Some(model.clone());
    }
    available.into_iter().find(supports_text)
}

fn is_chat(model: &ModelInfo) -> bool {
    matches!(model.r#type.as_deref(), None | Some("chat"))
}

pub(super) fn supports_text_pub(model: &ModelInfo) -> bool {
    supports_text(model)
}

fn supports_text(model: &ModelInfo) -> bool {
    (model.capabilities.input.is_empty() || model.capabilities.input.iter().any(|item| item.starts_with("text")))
        && (model.capabilities.output.is_empty()
            || model.capabilities.output.iter().any(|item| item.starts_with("text")))
}

fn merge_headers(
    base: Option<IndexMap<String, String>>,
    overlay: &IndexMap<String, String>,
) -> Option<IndexMap<String, String>> {
    // TS mergeHeaders keys by lowercase name; the later spelling wins at the later position.
    let mut result: IndexMap<String, String> = IndexMap::new();
    let put = |result: &mut IndexMap<String, String>, key: String, value: String| {
        if let Some(existing) = result.keys().find(|existing| existing.to_lowercase() == key.to_lowercase()).cloned() {
            result.shift_remove(&existing);
        }
        result.insert(key, value);
    };
    if let Some(base) = base {
        for (key, value) in base {
            put(&mut result, key, value);
        }
    }
    for (key, value) in overlay {
        put(&mut result, key.clone(), value.clone());
    }
    Some(result)
}

fn merge_overlay(
    base: Option<IndexMap<String, serde_json::Value>>,
    overlay: &IndexMap<String, serde_json::Value>,
) -> IndexMap<String, serde_json::Value> {
    let mut result: IndexMap<String, serde_json::Value> = base.unwrap_or_default();
    for (key, value) in overlay.iter() {
        match (result.get(key).cloned(), value) {
            (Some(serde_json::Value::Object(left)), serde_json::Value::Object(right)) => {
                let merged = merge_overlay(Some(left.into_iter().collect()), &right.clone().into_iter().collect());
                result.insert(key.clone(), serde_json::Value::Object(merged.into_iter().collect()));
            }
            _ => {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    result
}

fn merge_capabilities(
    config: &opencode_api_types::ConfigModelCapabilities,
    base: Option<ModelCapabilities>,
) -> ModelCapabilities {
    let fallback = base.unwrap_or(ModelCapabilities {
        tools: true,
        freeform: None,
        input: vec!["text".into(), "image".into()],
        output: vec!["text".into()],
        temperature: None,
    });
    ModelCapabilities {
        tools: config.tools.unwrap_or(fallback.tools),
        freeform: config.freeform.clone().or_else(|| fallback.freeform.clone()),
        input: config.input.clone().unwrap_or_else(|| fallback.input.clone()),
        output: config.output.clone().unwrap_or_else(|| fallback.output.clone()),
        temperature: config.temperature.or(fallback.temperature),
    }
}

fn merge_provider_settings(
    base: Option<ProviderSettings>,
    overlay: &opencode_api_types::ConfigProviderSettings,
) -> ProviderSettings {
    let mut result = base.unwrap_or_default();
    if overlay.timeout.is_some() {
        result.timeout = overlay.timeout.clone();
    }
    if overlay.header_timeout.is_some() {
        result.header_timeout = overlay.header_timeout.clone();
    }
    if overlay.chunk_timeout.is_some() {
        result.chunk_timeout = overlay.chunk_timeout.clone();
    }
    if overlay.compaction.is_some() {
        result.compaction = overlay.compaction.clone();
    }
    if overlay.cache.is_some() {
        result.cache = overlay.cache.clone();
    }
    if overlay.transport.is_some() {
        result.transport = overlay.transport.clone();
    }
    if overlay.encoding.is_some() {
        result.encoding = overlay.encoding.clone();
    }
    if overlay.tls.is_some() {
        result.tls = overlay.tls.clone();
    }
    for (key, value) in &overlay.extra {
        match value {
            Some(value) => {
                result.extra.insert(key.clone(), value.clone());
            }
            None => {
                result.extra.shift_remove(key);
            }
        }
    }
    result
}

fn model_settings_of_provider(settings: &ProviderSettings) -> opencode_api_types::ModelSettings {
    // Provider.modelSettings drops the provider-only named keys; compaction/cache/
    // encoding stay named, other extras pass through.
    let mut extra = settings.extra.clone();
    for key in ["timeout", "headerTimeout", "chunkTimeout", "transport", "tls"] {
        extra.shift_remove(key);
    }
    opencode_api_types::ModelSettings {
        compaction: settings.compaction.clone(),
        cache: settings.cache.clone(),
        encoding: settings.encoding.clone(),
        extra,
    }
}

fn merge_model_settings(
    base: Option<opencode_api_types::ModelSettings>,
    overlay: &opencode_api_types::ConfigModelSettings,
) -> opencode_api_types::ModelSettings {
    let mut result = base.unwrap_or_default();
    if overlay.compaction.is_some() {
        result.compaction = overlay.compaction.clone();
    }
    if overlay.cache.is_some() {
        result.cache = overlay.cache.clone();
    }
    if overlay.encoding.is_some() {
        result.encoding = overlay.encoding.clone();
    }
    for (key, value) in &overlay.extra {
        match value {
            Some(value) => {
                result.extra.insert(key.clone(), value.clone());
            }
            None => {
                result.extra.shift_remove(key);
            }
        }
    }
    result
}

fn merge_variant_settings(
    base: Option<ModelVariantSettings>,
    overlay: &opencode_api_types::ConfigModelVariantSettings,
) -> ModelVariantSettings {
    let mut result = base.unwrap_or_default();
    if overlay.compaction.is_some() {
        result.compaction = overlay.compaction.clone();
    }
    if overlay.encoding.is_some() {
        result.encoding = overlay.encoding.clone();
    }
    for (key, value) in &overlay.extra {
        match value {
            Some(value) => {
                result.extra.insert(key.clone(), value.clone());
            }
            None => {
                result.extra.shift_remove(key);
            }
        }
    }
    result
}

fn merge_compat(base: Option<ProviderCompatibility>, overlay: &ProviderCompatibility) -> ProviderCompatibility {
    let mut result = base.unwrap_or_default();
    if overlay.reasoning_field.is_some() {
        result.reasoning_field = overlay.reasoning_field.clone();
    }
    if overlay.require_reasoning.is_some() {
        result.require_reasoning = overlay.require_reasoning;
    }
    if overlay.max_tokens_field.is_some() {
        result.max_tokens_field = overlay.max_tokens_field.clone();
    }
    if overlay.require_finish_reason.is_some() {
        result.require_finish_reason = overlay.require_finish_reason;
    }
    if overlay.require_assistant_after_tool.is_some() {
        result.require_assistant_after_tool = overlay.require_assistant_after_tool;
    }
    if overlay.supports_prompt_cache_key.is_some() {
        result.supports_prompt_cache_key = overlay.supports_prompt_cache_key;
    }
    if overlay.stream_usage.is_some() {
        result.stream_usage = overlay.stream_usage;
    }
    if overlay.cache_format.is_some() {
        result.cache_format = overlay.cache_format.clone();
    }
    if overlay.require_signature.is_some() {
        result.require_signature = overlay.require_signature;
    }
    if overlay.media_input.is_some() {
        result.media_input = overlay.media_input.clone();
    }
    result
}

fn merge_model_compat(
    base: Option<opencode_api_types::ModelCompatibility>,
    overlay: &opencode_api_types::ModelCompatibility,
) -> opencode_api_types::ModelCompatibility {
    let mut result = base.unwrap_or_default();
    if overlay.reasoning_field.is_some() {
        result.reasoning_field = overlay.reasoning_field.clone();
    }
    if overlay.require_reasoning.is_some() {
        result.require_reasoning = overlay.require_reasoning;
    }
    if overlay.max_tokens_field.is_some() {
        result.max_tokens_field = overlay.max_tokens_field.clone();
    }
    if overlay.require_finish_reason.is_some() {
        result.require_finish_reason = overlay.require_finish_reason;
    }
    if overlay.require_assistant_after_tool.is_some() {
        result.require_assistant_after_tool = overlay.require_assistant_after_tool;
    }
    if overlay.supports_prompt_cache_key.is_some() {
        result.supports_prompt_cache_key = overlay.supports_prompt_cache_key;
    }
    if overlay.stream_usage.is_some() {
        result.stream_usage = overlay.stream_usage;
    }
    if overlay.cache_format.is_some() {
        result.cache_format = overlay.cache_format.clone();
    }
    if overlay.require_signature.is_some() {
        result.require_signature = overlay.require_signature;
    }
    if overlay.supports_thinking_block_binding.is_some() {
        result.supports_thinking_block_binding = overlay.supports_thinking_block_binding;
    }
    if overlay.supports_effort_updates.is_some() {
        result.supports_effort_updates = overlay.supports_effort_updates;
    }
    if overlay.supports_system_updates.is_some() {
        result.supports_system_updates = overlay.supports_system_updates;
    }
    if overlay.media_input.is_some() {
        result.media_input = overlay.media_input.clone();
    }
    result
}

fn default_variants(model: &ModelInfo, provider_package: Option<&str>) -> Vec<ModelVariant> {
    // Variant.resolve with the default effort support.
    let package = model.package.as_deref().or(provider_package);
    match package {
        Some(package) => variant::resolve(
            &variant::Ctx {
                model_id: &model.model_id,
                provider_id: model.provider_id.as_str(),
                package,
                output_limit: model.limit.output,
            },
            &[variant::Support::Effort(None)],
        ),
        None => Vec::new(),
    }
}

fn resolve_reasoning_variants(
    model: &ModelInfo,
    provider_package: Option<&str>,
    reasoning: &ConfigModelReasoning,
) -> Vec<ModelVariant> {
    let package = model.package.as_deref().or(provider_package);
    match package {
        Some(package) => variant::resolve(
            &variant::Ctx {
                model_id: &model.model_id,
                provider_id: model.provider_id.as_str(),
                package,
                output_limit: model.limit.output,
            },
            &variant::supports(reasoning),
        ),
        None => Vec::new(),
    }
}
// ---------------------------------------------------------------------------
// Bundled models.dev catalog -- implemented in `catalogs::models_dev` (the full
// models.dev pipeline plus the plugin snapshots filter). The helpers below feed
// `providers_for`/`models_for` from that module; nothing here talks to TypeScript.
// ---------------------------------------------------------------------------

pub(super) fn warm_up_catalog() {
    models_dev::warm_up();
}

fn catalog_providers(input: &Input) -> Vec<ProviderInfo> {
    let speeds = flag_enabled(&input.entries, "model_speeds");
    let promotions = flag_enabled(&input.entries, "model_promotions");
    models_dev::snapshots(speeds, promotions).iter().map(|(info, _, _)| info.clone()).collect()
}

fn catalog_environments() -> std::sync::Arc<std::collections::HashMap<String, Vec<String>>> {
    models_dev::environments()
}

/// Bundled catalog snapshots without a location fold (integration catalog base).
pub(super) fn models_dev_snapshots() -> Vec<(ProviderInfo, Vec<ModelInfo>, Vec<String>)> {
    models_dev::snapshots(false, false).iter().cloned().collect()
}

fn catalog_models(input: &Input) -> Vec<ModelInfo> {
    let speeds = flag_enabled(&input.entries, "model_speeds");
    let promotions = flag_enabled(&input.entries, "model_promotions");
    models_dev::snapshots(speeds, promotions)
        .iter()
        .flat_map(|(_, models, _)| models.iter())
        .filter(|model| is_chat(model) && supports_text(model))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Markdown frontmatter (YAML subset)
// ---------------------------------------------------------------------------

/// Parse `---` frontmatter into a flat JSON object plus the body. Covers the scalar,
/// nested-map, and list shapes config markdown uses; exotic YAML (anchors, tags,
/// multi-line plain scalars) is outside this slice.
fn parse_frontmatter(content: &str) -> Option<(serde_json::Map<String, serde_json::Value>, &str)> {
    let (frontmatter, body) = split_frontmatter(content)?;
    let trimmed = frontmatter.trim();
    if trimmed.is_empty() {
        return Some((serde_json::Map::new(), body));
    }
    match parse_yaml_document(trimmed)? {
        serde_json::Value::Object(map) => Some((map, body)),
        _ => None,
    }
}

fn split_frontmatter(content: &str) -> Option<(&str, &str)> {
    let rest = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        if text == "---" || text == "..." {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

fn yaml_lines(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .map(|line| {
            let width = line.len() - line.trim_start_matches(' ').len();
            (width, line.trim().to_owned())
        })
        .collect()
}

fn parse_yaml_document(text: &str) -> Option<serde_json::Value> {
    let lines = yaml_lines(text);
    if lines.is_empty() {
        return Some(serde_json::Value::Null);
    }
    let mut parser = YamlParser { lines, index: 0 };
    let indent = parser.lines[0].0;
    parser.parse_block(indent)
}

struct YamlParser {
    lines: Vec<(usize, String)>,
    index: usize,
}

impl YamlParser {
    fn parse_block(&mut self, indent: usize) -> Option<serde_json::Value> {
        if self.index >= self.lines.len() {
            return Some(serde_json::Value::Null);
        }
        let (current_indent, first) = self.lines[self.index].clone();
        if current_indent < indent {
            return Some(serde_json::Value::Null);
        }
        if first == "-" || first.starts_with("- ") {
            let mut items = Vec::new();
            while self.index < self.lines.len() {
                let (line_indent, line) = self.lines[self.index].clone();
                if line_indent != indent || !(line == "-" || line.starts_with("- ")) {
                    break;
                }
                self.index += 1;
                let rest = line.strip_prefix("- ").unwrap_or("").trim();
                if rest.is_empty() {
                    items.push(self.parse_block(indent + 1).unwrap_or(serde_json::Value::Null));
                } else if let Some((key, value)) = split_key(rest) {
                    let mut map = serde_json::Map::new();
                    self.insert(&mut map, &key, &value, indent + 2);
                    while self.index < self.lines.len() {
                        let (next_indent, next_line) = self.lines[self.index].clone();
                        if next_indent <= indent {
                            break;
                        }
                        match split_key(&next_line) {
                            Some((next_key, next_value)) => {
                                self.index += 1;
                                self.insert(&mut map, &next_key, &next_value, next_indent);
                            }
                            None => break,
                        }
                    }
                    items.push(serde_json::Value::Object(map));
                } else {
                    items.push(parse_yaml_scalar(rest));
                }
            }
            return Some(serde_json::Value::Array(items));
        }
        let mut map = serde_json::Map::new();
        while self.index < self.lines.len() {
            let (line_indent, line) = self.lines[self.index].clone();
            if line_indent != indent {
                break;
            }
            let Some((key, value)) = split_key(&line) else { break };
            self.index += 1;
            self.insert(&mut map, &key, &value, indent);
        }
        Some(serde_json::Value::Object(map))
    }

    fn insert(&mut self, map: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &str, indent: usize) {
        let value = value.trim();
        if matches!(value, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            let mut parts = Vec::new();
            while self.index < self.lines.len() {
                let (next_indent, next_line) = self.lines[self.index].clone();
                if next_indent <= indent {
                    break;
                }
                parts.push(next_line);
                self.index += 1;
            }
            map.insert(key.to_owned(), serde_json::Value::String(parts.join("\n")));
            return;
        }
        if !value.is_empty() {
            map.insert(key.to_owned(), parse_yaml_scalar(value));
            return;
        }
        if self.index < self.lines.len() && self.lines[self.index].0 > indent {
            let nested_indent = self.lines[self.index].0;
            if let Some(nested) = self.parse_block(nested_indent) {
                map.insert(key.to_owned(), nested);
                return;
            }
        }
        map.insert(key.to_owned(), serde_json::Value::Null);
    }
}

fn split_key(line: &str) -> Option<(String, String)> {
    let mut quote: Option<char> = None;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (position, (byte, c)) in chars.iter().enumerate() {
        match quote {
            Some(q) => {
                if *c == q {
                    quote = None;
                }
            }
            None if *c == '"' || *c == '\'' => quote = Some(*c),
            None if *c == ':' => {
                if position + 1 >= chars.len() {
                    return Some((unquote_key(&line[..*byte]), String::new()));
                }
                if chars[position + 1].1 == ' ' {
                    let key = unquote_key(&line[..*byte]);
                    let value_byte = chars[position + 1].0;
                    return Some((key, line[value_byte..].trim().to_owned()));
                }
            }
            _ => {}
        }
    }
    None
}

fn unquote_key(key: &str) -> String {
    match parse_yaml_scalar(key.trim()) {
        serde_json::Value::String(text) => text,
        _ => key.trim().to_owned(),
    }
}

fn parse_yaml_scalar(text: &str) -> serde_json::Value {
    let text = text.trim();
    if text.is_empty() || matches!(text, "~" | "null" | "Null" | "NULL") {
        return serde_json::Value::Null;
    }
    if text.starts_with('[') && text.ends_with(']') {
        let inner = &text[1..text.len() - 1];
        if inner.trim().is_empty() {
            return serde_json::Value::Array(Vec::new());
        }
        return serde_json::Value::Array(split_flow(inner).iter().map(|item| parse_yaml_scalar(item)).collect());
    }
    if text.starts_with('{') && text.ends_with('}') {
        let inner = &text[1..text.len() - 1];
        let mut map = serde_json::Map::new();
        for entry in split_flow(inner) {
            if let Some((key, value)) = split_key(&entry) {
                map.insert(key, parse_yaml_scalar(&value));
            }
        }
        return serde_json::Value::Object(map);
    }
    if text.len() >= 2
        && ((text.starts_with('"') && text.ends_with('"')) || (text.starts_with('\'') && text.ends_with('\'')))
    {
        let inner = &text[1..text.len() - 1];
        if text.starts_with('"') {
            return serde_json::Value::String(unescape_double(inner));
        }
        return serde_json::Value::String(inner.replace("''", "'"));
    }
    let plain = match text.find(" #") {
        Some(index) => text[..index].trim_end(),
        None => text,
    };
    match plain {
        "true" | "True" | "TRUE" => return serde_json::Value::Bool(true),
        "false" | "False" | "FALSE" => return serde_json::Value::Bool(false),
        _ => {}
    }
    if let Ok(int) = plain.parse::<i64>()
        && plain == int.to_string()
    {
        return serde_json::json!(int);
    }
    if let Ok(float) = plain.parse::<f64>()
        && (plain.contains('.') || plain.contains('e') || plain.contains('E'))
    {
        return serde_json::json!(float);
    }
    serde_json::Value::String(plain.to_owned())
}

fn split_flow(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for c in inner.chars() {
        match quote {
            Some(q) => {
                current.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                current.push(c);
            }
            None if (c == '[' || c == '{') => {
                depth += 1;
                current.push(c);
            }
            None if (c == ']' || c == '}') => {
                depth -= 1;
                current.push(c);
            }
            None if c == ',' && depth == 0 => {
                parts.push(current.trim().to_owned());
                current.clear();
            }
            None => current.push(c),
        }
    }
    if !current.trim().is_empty() {
        parts.push(current.trim().to_owned());
    }
    parts
}

fn unescape_double(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn relative_path(directory: &str, filepath: &Path) -> String {
    let target = filepath.to_string_lossy();
    Flavor::Posix.relative(directory, &target)
}

fn strip_prefix_any<'a>(value: &'a str, prefixes: &[&str]) -> &'a str {
    for prefix in prefixes {
        if let Some(rest) = value.strip_prefix(prefix) {
            return rest;
        }
    }
    value
}
