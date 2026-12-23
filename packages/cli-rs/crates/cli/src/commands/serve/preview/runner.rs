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

use std::collections::{BTreeMap, HashMap};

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
    SessionMessageAssistantTool, SessionMessageAssistantToolState, SessionMessageAssistantToolTime,
    SessionMessageCompaction, SessionMessageCompactionCompleted, SessionMessageIdle, SessionMessageInfo,
    SessionMessageToolStateCompleted, SessionMessageToolStateError, SessionReasoningDelta, SessionReasoningEnded,
    SessionReasoningStarted, SessionReasoningStartedData, SessionRetryScheduled, SessionRetryScheduledData,
    SessionStepEnded, SessionStepEndedData, SessionStepFailed, SessionStepFailedData, SessionStepFirstToken,
    SessionStepFirstTokenData, SessionStepStarted, SessionStepStartedData, SessionStepStreamed, SessionStructuredError,
    SessionTextDelta, SessionTextDeltaData, SessionTextEnded, SessionTextStarted, SessionTextStartedData,
    SessionToolCalled, SessionToolCalledData, SessionToolDurable, SessionToolDurableData, SessionToolFailed,
    SessionToolFailedData, SessionToolInputDelta, SessionToolInputDeltaData, SessionToolInputEnded,
    SessionToolInputEndedData, SessionToolInputStarted, SessionToolInputStartedData, SessionToolProgress,
    SessionToolProgressData, SessionToolSuccess, SessionToolSuccessData, TokenUsageInfo, TokenUsageInfoCache,
    ToolContent, ToolTextContent, tag,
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
    if package != "@opencode/ai/providers/openai-compatible" && package != "aisdk:@ai-sdk/openai-compatible" {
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

/// Builds a decisions model for `generate.decisions` (TS
/// `ModelResolver` media path): TypeSafe packages build the System One
/// provider handle; the openai-compatible package keeps the existing
/// `provider_for` route. Other packages fail with the same loud error
/// `provider_for` already produces.
pub(super) fn decision_model_for(
    session_model: &ModelRef,
    config: &serde_json::Value,
) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    // Effective package: the model's own `package` wins over the provider's
    // (TS `RuntimeInfo.package` resolution in the media path).
    let package = provider_config
        .get("models")
        .and_then(|models| models.get(session_model.id.as_str()))
        .and_then(|model| model.get("package"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| provider_config.get("package").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_default();
    if package != "@opencode/ai/providers/typesafe-ai/decisions" && package != "aisdk:@ai-sdk/typesafe-ai" {
        let provider = provider_for(session_model, config)?;
        return Ok(provider.decision(session_model.id.clone()));
    }
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    let base_url =
        settings.get("baseURL").and_then(serde_json::Value::as_str).unwrap_or("https://api.typesafe.ai/v1").to_owned();
    let provider = opencode_ai::providers::typesafe_ai::TypeSafeAi::from_env().base_url(base_url);
    let provider = match settings.get("apiKey").and_then(serde_json::Value::as_str) {
        Some(key) => provider.api_key(key.to_owned()),
        None => provider,
    };
    Ok(provider.decision(session_model.id.clone()))
}

/// Builds a transcription model for `generate.transcription` (TS media
/// resolution): packages with a dedicated Rust speech-to-text handle
/// (ElevenLabs, AssemblyAI, Deepgram, Google, OpenAI; native entrypoint
/// or `aisdk:` spec) build that provider; everything else keeps the
/// existing `provider_for` route. Effective package is the model's own
/// when set.
pub(super) fn transcription_model_for(
    session_model: &ModelRef,
    config: &serde_json::Value,
) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config
        .get("models")
        .and_then(|models| models.get(session_model.id.as_str()))
        .and_then(|model| model.get("package"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| provider_config.get("package").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_default();
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    let base_url = settings.get("baseURL").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let api_key = settings.get("apiKey").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    match package.as_str() {
        "@opencode/ai/providers/elevenlabs" | "aisdk:@ai-sdk/elevenlabs" => {
            let provider = opencode_ai::providers::elevenlabs::ElevenLabs::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider.base_url("https://api.elevenlabs.io".to_owned()),
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.transcription(session_model.id.clone()))
        }
        "@opencode/ai/providers/assemblyai/transcriptions" | "aisdk:@ai-sdk/assemblyai" => {
            let provider = opencode_ai::providers::assemblyai::AssemblyAi::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.transcription(session_model.id.clone()))
        }
        "@opencode/ai/providers/deepgram/transcriptions" | "aisdk:@ai-sdk/deepgram" => {
            let provider = opencode_ai::providers::deepgram::Deepgram::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.transcription(session_model.id.clone()))
        }
        "@opencode/ai/providers/google/transcriptions" => {
            let provider = opencode_ai::providers::google::Google::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.transcription(session_model.id.clone()))
        }
        "@opencode/ai/providers/openai/transcriptions" | "aisdk:@ai-sdk/openai" => {
            let provider = opencode_ai::providers::openai::OpenAi::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.transcription(session_model.id.clone()))
        }
        _ => {
            let provider = provider_for(session_model, config)?;
            Ok(provider.transcription(session_model.id.clone()))
        }
    }
}

/// Builds a video model for `generate.video` (TS media resolution):
/// Seedance packages (native `@opencode/ai/providers/byteplus/videos`
/// and `@opencode/ai/providers/volcengine/videos`) build the BytePlus /
/// Volcengine Seedance provider handles; everything else keeps the
/// existing `provider_for` route. Effective package is the model's own
/// when set.
pub(super) fn video_model_for(
    session_model: &ModelRef,
    config: &serde_json::Value,
) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config
        .get("models")
        .and_then(|models| models.get(session_model.id.as_str()))
        .and_then(|model| model.get("package"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| provider_config.get("package").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_default();
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    let base_url = settings.get("baseURL").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let api_key = settings.get("apiKey").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    match package.as_str() {
        "@opencode/ai/providers/byteplus/videos" => {
            let provider = opencode_ai::providers::byteplus::BytePlus::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.video(session_model.id.clone()))
        }
        "@opencode/ai/providers/volcengine/videos" => {
            let provider = opencode_ai::providers::volcengine::Volcengine::from_env();
            let provider = match base_url {
                Some(url) => provider.base_url(url),
                None => provider,
            };
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.video(session_model.id.clone()))
        }
        _ => {
            let provider = provider_for(session_model, config)?;
            provider
                .video_with(session_model.id.clone(), opencode_ai::provider::ModelDefinition::default())
                .map_err(|error| error.to_string())
        }
    }
}

/// Construction keys already fired this process, keyed by hook name.
/// TS builds `sdk` once per provider+package+settings+headers+body key
/// and `language` once per key additionally including id/modelID/limit;
/// cache hits return silently without re-running hooks, so a model
/// constructed before a plugin subscribed is never replayed to it.
static AISDK_FIRED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn aisdk_fired() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    AISDK_FIRED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

fn aisdk_claim(kind: &str, key: &str) -> bool {
    match aisdk_fired().lock() {
        Ok(mut guard) => guard.insert(format!("{kind}\0{key}")),
        Err(_) => true,
    }
}

/// Builds the model for a session step (TS `ModelResolver` + `AISDK.language`):
/// for an `aisdk:` package, the executed plugins' `sdk`/`language` hooks run
/// (once per construction key, claimed even without subscribers like TS's
/// object caches), then the package maps to a Rust protocol provider
/// (chat/responses/messages/generate-content) built from the original
/// settings and the model's headers/body. A spec with no Rust protocol
/// equivalent fails loudly with TS's InitError wording instead of falling
/// back. Native packages build directly and never fire the hooks (TS
/// `loadCatalogPackage` path), exactly as before. Hook mutations of
/// `options`/`package`/`model` are not re-applied: TS's host mirror reflects
/// only `sdk`/`language` back, and the builtin dynamic factory has already
/// consumed the original options by the time user hooks run.
pub(super) async fn build_model_for(
    root: &str,
    session_model: &ModelRef,
    config: &serde_json::Value,
) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|p| p.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config.get("package").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    if !package.starts_with("aisdk:") {
        return construct_model(session_model, &package, &settings, Some(root));
    }
    let loaded = super::plugin::loaded_locals_cached(root).await;
    // TS `sdkKey`: providerID + canonical + package + settings + headers + body.
    // TS `language` key additionally includes id/modelID/limit.
    let sdk_key = serde_json::json!({
        "providerID": provider_id,
        "package": package,
        "settings": settings,
    })
    .to_string();
    let language_key = serde_json::json!({
        "providerID": provider_id,
        "id": session_model.id,
        "package": package,
        "settings": settings,
    })
    .to_string();
    let sdk_first = aisdk_claim("sdk", &sdk_key);
    let language_first = aisdk_claim("language", &language_key);
    // TS host wraps each callback with an `output` mirror and reflects ONLY
    // `sdk`/`language` back into its event (`host.ts`), but `event.options`
    // is the same object the builtin dynamic factory later consumes
    // (`dynamic.ts` registers last) — so `options` mutations DO reach the
    // wire, but only on the dynamic `aisdk:` path. Specs TS rewrites to a
    // native entrypoint (`AISDKNative.rewrite`: PACKAGES/HOSTS/mantle/
    // azure) resolve through `loadCatalogPackage` and never fire these
    // hooks at all. Mirror that here: only a first claim on a
    // non-rewritten spec applies the returned `options`.
    let dynamic = !aisdk_rewritten_to_native(&package, provider_id);
    let mut effective = settings.clone();
    if sdk_first {
        let mut payload = serde_json::json!({
            "model": { "providerID": provider_id, "id": session_model.id },
            "package": package,
            "options": effective.clone(),
        });
        for plugin in loaded.iter().filter(|p| p.aisdk_hooks.iter().any(|h| h == "sdk")) {
            if let Ok(returned) = plugin.call_aisdk_hook("sdk", payload.clone()).await
                && dynamic
                && let Some(options) = returned.get("options").filter(|v| !v.is_null()).cloned()
            {
                payload["options"] = options.clone();
                effective = options;
            }
        }
    }
    if language_first {
        let mut payload = serde_json::json!({
            "model": { "providerID": provider_id, "id": session_model.id },
            "options": effective.clone(),
            "sdk": serde_json::Value::Null,
            "language": serde_json::Value::Null,
        });
        for plugin in loaded.iter().filter(|p| p.aisdk_hooks.iter().any(|h| h == "language")) {
            if let Ok(returned) = plugin.call_aisdk_hook("language", payload.clone()).await
                && dynamic
                && let Some(options) = returned.get("options").filter(|v| !v.is_null()).cloned()
            {
                payload["options"] = options.clone();
                effective = options;
            }
        }
    }
    construct_model(session_model, &package, &effective, Some(root))
}

/// Whether TS rewrites this `aisdk:` spec to a native `@opencode/ai`
/// entrypoint at registration (`AISDKNative.rewrite`/`resolve`/`native`):
/// PACKAGES table, per-host tables (matched on providerID), the Bedrock
/// Mantle special case, or Azure chat shape. Rewritten specs resolve via
/// `loadCatalogPackage` and never enter `AISDK.language`, so `sdk`/
/// `language` hooks cannot mutate their construction. Everything else
/// stays on the dynamic path where the builtin factory consumes the
/// (possibly hook-mutated) `options`.
fn aisdk_rewritten_to_native(package: &str, provider_id: &str) -> bool {
    let Some(spec) = package.strip_prefix("aisdk:") else { return false };
    if matches!(
        spec,
        "@ai-sdk/amazon-bedrock"
            | "@ai-sdk/alibaba"
            | "@ai-sdk/anthropic"
            | "@ai-sdk/azure"
            | "@ai-sdk/cerebras"
            | "@ai-sdk/cohere"
            | "@ai-sdk/deepinfra"
            | "@ai-sdk/google"
            | "@ai-sdk/google-vertex"
            | "@ai-sdk/google-vertex/anthropic"
            | "@ai-sdk/groq"
            | "@ai-sdk/mistral"
            | "@ai-sdk/openai"
            | "@ai-sdk/openai-compatible"
            | "@ai-sdk/togetherai"
            | "@ai-sdk/xai"
            | "@ai-sdk/gateway"
            | "@openrouter/ai-sdk-provider"
            | "ai-gateway-provider"
            | "venice-ai-sdk-provider"
    ) {
        return true;
    }
    if spec == "@ai-sdk/amazon-bedrock/mantle" {
        return true;
    }
    // Per-host rewrites (`HOSTS` in aisdk-native.ts), keyed by providerID.
    let host_specs: &[&str] = match provider_id {
        "alibaba"
        | "alibaba-cn"
        | "alibaba-coding-plan"
        | "alibaba-token-plan"
        | "alibaba-token-plan-cn"
        | "kimi-for-coding"
        | "moonshotai"
        | "moonshotai-cn" => &["@ai-sdk/openai-compatible", "@ai-sdk/anthropic", "@ai-sdk/openai"],
        "baseten" | "deepseek" | "digitalocean" | "fireworks-ai" | "cloudflare-workers-ai" => {
            &["@ai-sdk/openai-compatible"]
        }
        "cloudflare-ai-gateway" => {
            &["@ai-sdk/anthropic", "@ai-sdk/openai", "@ai-sdk/openai-compatible", "ai-gateway-provider"]
        }
        "cohere" | "zai" | "zhipuai" => &["@ai-sdk/openai-compatible"],
        "google-vertex" => &["@ai-sdk/openai-compatible", "@ai-sdk/mistral"],
        "meta" => &["@ai-sdk/openai-compatible", "@ai-sdk/anthropic", "@ai-sdk/openai"],
        "minimax" | "minimax-cn" | "minimax-coding-plan" | "minimax-cn-coding-plan" => {
            &["@ai-sdk/openai-compatible", "@ai-sdk/anthropic", "@ai-sdk/openai"]
        }
        "zai-coding-plan" => &["@ai-sdk/openai-compatible", "@ai-sdk/anthropic", "@ai-sdk/openai"],
        _ => &[],
    };
    host_specs.contains(&spec)
}

/// Synchronous construction without hook firing (title/transient paths, which
/// keep the previously verified hook-frequency behavior): native
/// openai-compatible plus `aisdk:` specs with a Rust protocol equivalent.
pub(super) fn model_for(session_model: &ModelRef, config: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    let provider_config = config
        .get("providers")
        .and_then(|providers| providers.get(provider_id))
        .ok_or_else(|| format!("provider `{provider_id}` is not configured for the native preview server"))?;
    let package = provider_config.get("package").and_then(serde_json::Value::as_str).unwrap_or("");
    let settings = provider_config.get("settings").cloned().unwrap_or(serde_json::Value::Null);
    construct_model(session_model, package, &settings, None)
}

/// The language wire API an `aisdk:` spec builds on in Rust (the protocols
/// `opencode-ai` serves). Specs outside this table have no Rust equivalent
/// and fail construction loudly (recorded limit; TS would npm-load them).
fn aisdk_protocol(spec: &str) -> Option<&'static str> {
    match spec {
        "@ai-sdk/openai-compatible"
        | "@ai-sdk/amazon-bedrock/mantle"
        | "@ai-sdk/azure"
        | "@ai-sdk/cerebras"
        | "@ai-sdk/cohere"
        | "@ai-sdk/deepinfra"
        | "@ai-sdk/groq"
        | "@ai-sdk/mistral"
        | "@ai-sdk/perplexity"
        | "@ai-sdk/togetherai"
        | "@ai-sdk/xai"
        | "@openrouter/ai-sdk-provider"
        | "ai-gateway-provider"
        | "@ai-sdk/gateway" => Some("chat-completions"),
        "@ai-sdk/openai" | "@ai-sdk/open-responses" => Some("responses"),
        "@ai-sdk/amazon-bedrock" => Some("converse"),
        "@ai-sdk/anthropic" => Some("messages"),
        "@ai-sdk/typesafe-ai" => Some("decisions"),
        "venice-ai-sdk-provider" => Some("venice-chat"),
        "merge-gateway-ai-sdk-provider"
        | "@aihubmix/ai-sdk-provider"
        | "@qvac/ai-sdk-provider"
        | "@saladtechnologies-oss/ai-sdk-provider" => Some("chat-completions"),
        "@ai-sdk/alibaba" => Some("alibaba-chat"),
        "@jerome-benoit/sap-ai-provider" | "@jerome-benoit/sap-ai-provider-v2" => Some("sap-ai"),
        "watsonx-ai-provider" => Some("watsonx"),
        "gitlab-ai-provider" => Some("gitlab"),
        "@ai-sdk/google" | "@ai-sdk/google-vertex" => Some("generate-content"),
        "@ai-sdk/google-vertex/anthropic" => Some("vertex-messages"),
        _ => None,
    }
}

fn construct_model(
    session_model: &ModelRef,
    package: &str,
    settings: &serde_json::Value,
    executor_root: Option<&str>,
) -> Result<opencode_ai::Model, String> {
    let provider_id = session_model.provider_id.as_str();
    // Bedrock builds without a configured baseURL (regional endpoint +
    // SigV4/bearer auth from settings), so it branches before that guard.
    if package == "@opencode/ai/providers/amazon-bedrock" || package == "aisdk:@ai-sdk/amazon-bedrock" {
        return construct_bedrock(session_model, settings);
    }
    // Alibaba placement (region/workspace/baseURL) likewise needs no baseURL.
    if package == "@opencode/ai/providers/alibaba"
        || package == "@opencode/ai/providers/alibaba/chat"
        || package == "aisdk:@ai-sdk/alibaba"
    {
        return construct_alibaba(session_model, settings);
    }
    // SAP AI Core resolves its endpoint + OAuth token per call from the
    // service key, so it branches before the baseURL guard like Bedrock.
    if package == "aisdk:@jerome-benoit/sap-ai-provider" || package == "aisdk:@jerome-benoit/sap-ai-provider-v2" {
        return construct_sap(session_model, settings);
    }
    // watsonx.ai resolves its IAM token per call from the API key, so it
    // branches before the baseURL guard like SAP (regional base optional).
    if package == "aisdk:watsonx-ai-provider" {
        return construct_watsonx(session_model, settings);
    }
    // GitLab resolves its direct-access token per call from the API key,
    // so it branches before the baseURL guard like SAP/watsonx.
    if package == "aisdk:gitlab-ai-provider" {
        return construct_gitlab(session_model, settings, executor_root);
    }
    // Google AI Plan (`google-ai-plan` provider, interactions package):
    // per-user-quota endpoint from the TS builtin settings.
    if package == "@opencode/ai/providers/google/interactions" {
        let base_url = settings
            .get("baseURL")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("https://generativelanguage.googleapis.com/v1beta")
            .to_owned();
        let provider = opencode_ai::providers::google::Google::with_id(provider_id).base_url(base_url);
        let provider = match settings.get("apiKey").and_then(serde_json::Value::as_str) {
            Some(key) => provider.api_key(key.to_owned()),
            None => provider,
        };
        return Ok(provider.interactions(session_model.id.clone()));
    }
    if package == "@opencode/ai/providers/venice" || package == "aisdk:venice-ai-sdk-provider" {
        let base_url = settings
            .get("baseURL")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("https://api.venice.ai/api/v1")
            .to_owned();
        let provider = opencode_ai::providers::venice::Venice::from_env().base_url(base_url);
        let provider = match settings.get("apiKey").and_then(serde_json::Value::as_str) {
            Some(key) => provider.api_key(key.to_owned()),
            None => provider,
        };
        return Ok(provider.chat(session_model.id.clone()));
    }
    let base_url = settings
        .get("baseURL")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("provider `{provider_id}` has no settings.baseURL"))?
        .to_owned();
    let api_key = settings.get("apiKey").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let model_id = session_model.id.clone();
    if package == "@opencode/ai/providers/openai-compatible" {
        let provider = opencode_ai::providers::openai_compatible::OpenAiCompatible::with_id(provider_id, base_url);
        let provider = match api_key {
            Some(key) => provider.api_key(key),
            None => provider,
        };
        return Ok(provider.model(model_id));
    }
    let Some(spec) = package.strip_prefix("aisdk:") else {
        return Err(format!(
            "provider `{provider_id}` uses package `{package}`, which the native preview server does not support yet"
        ));
    };
    let Some(api) = aisdk_protocol(spec) else {
        return Err(format!("Unsupported package aisdk:{spec}"));
    };
    match api {
        // The aihubmix package mounts its routes under `/v1` unconditionally
        // (`${ROOT}/v1${path}`, ROOT = baseURL with one trailing slash
        // stripped): a bare-origin baseURL (the catalog's
        // `https://aihubmix.com`) lands on `/v1/chat/completions`, and a base
        // already ending in `/v1` doubles it — both verified against the
        // real package and the TS server log. It also sends
        // `APP-Code: WHVL9885` (package default `appCode`) on every request.
        "chat-completions" if spec == "@aihubmix/ai-sdk-provider" => {
            let base_url = format!("{}/v1", base_url.strip_suffix('/').unwrap_or(&base_url));
            let app_code = settings.get("appCode").and_then(serde_json::Value::as_str).unwrap_or("WHVL9885");
            let provider = opencode_ai::providers::openai_compatible::OpenAiCompatible::with_id(provider_id, base_url)
                .header("APP-Code", app_code);
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.chat(model_id))
        }
        "venice-chat" => {
            let provider = opencode_ai::providers::venice::Venice::from_env().base_url(base_url);
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.chat(model_id))
        }
        "alibaba-chat" => construct_alibaba(session_model, settings),
        "sap-ai" => construct_sap(session_model, settings),
        "watsonx" => construct_watsonx(session_model, settings),
        "gitlab" => construct_gitlab(session_model, settings, executor_root),
        "vertex-messages" => construct_vertex_messages(session_model, settings),
        "converse" => construct_bedrock(session_model, settings),
        "chat-completions" => {
            let provider = opencode_ai::providers::openai_compatible::OpenAiCompatible::with_id(provider_id, base_url);
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.chat(model_id))
        }
        "responses" => {
            let mut builder = opencode_ai::providers::openai::OpenAi::builder().base_url(base_url);
            if let Some(key) = api_key {
                builder = builder.api_key(key);
            }
            Ok(builder.build().responses(model_id))
        }
        "messages" => {
            let provider =
                opencode_ai::providers::anthropic_compatible::AnthropicCompatible::with_id(provider_id, base_url);
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.messages(model_id))
        }
        _ => {
            let provider = opencode_ai::providers::google::Google::from_env().base_url(base_url);
            let provider = match api_key {
                Some(key) => provider.api_key(key),
                None => provider,
            };
            Ok(provider.gemini(model_id))
        }
    }
}

/// Builds a Bedrock Converse model from provider settings (TS
/// `@opencode/ai/providers/amazon-bedrock` / `@ai-sdk/amazon-bedrock`
/// options): bearer `apiKey` or static SigV4 `credentials`
/// (`accessKeyId`/`secretAccessKey`/`sessionToken`), `region`, `profile`,
/// optional `auth` mode and `baseURL` override.
fn construct_bedrock(session_model: &ModelRef, settings: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    use opencode_ai::providers::amazon_bedrock::{AwsAuthMode, AwsCredentials};
    let model_id = session_model.id.clone();
    let mut builder = opencode_ai::providers::amazon_bedrock::AmazonBedrock::builder();
    if let Some(region) = settings.get("region").and_then(serde_json::Value::as_str) {
        builder = builder.region(region.to_owned());
    }
    if let Some(profile) = settings.get("profile").and_then(serde_json::Value::as_str) {
        builder = builder.profile(profile.to_owned());
    }
    if let Some(base_url) = settings.get("baseURL").and_then(serde_json::Value::as_str) {
        builder = builder.base_url(base_url.to_owned());
    }
    if let Some(top_p) = settings.get("topP").and_then(serde_json::Value::as_f64) {
        builder = builder.top_p(top_p);
    }
    match settings.get("auth").and_then(serde_json::Value::as_str) {
        Some("bearer") => builder = builder.auth_mode(AwsAuthMode::Bearer),
        Some("sigv4") => builder = builder.auth_mode(AwsAuthMode::SigV4),
        _ => {}
    }
    if let Some(credentials) = settings.get("credentials") {
        let region = credentials.get("region").and_then(serde_json::Value::as_str).unwrap_or("us-east-1");
        let access_key_id = credentials.get("accessKeyId").and_then(serde_json::Value::as_str).unwrap_or_default();
        let secret_access_key =
            credentials.get("secretAccessKey").and_then(serde_json::Value::as_str).unwrap_or_default();
        let mut aws = AwsCredentials::new(region, access_key_id, secret_access_key);
        if let Some(token) =
            settings.get("credentials").and_then(|c| c.get("sessionToken")).and_then(serde_json::Value::as_str)
        {
            aws = aws.session_token(token.to_owned());
        }
        builder = builder.credentials(aws);
    }
    if let Some(api_key) = settings.get("apiKey").and_then(serde_json::Value::as_str) {
        builder = builder.api_key(api_key.to_owned());
    }
    let provider = builder.build().map_err(|error| error.to_string())?;
    Ok(provider.converse(model_id))
}

/// Builds an Alibaba Chat Completions model (`@ai-sdk/alibaba` and the
/// native `alibaba`/`alibaba/chat` packages): placement from settings
/// (`region`, `workspaceID`, `baseURL`) onto `AlibabaConfig`, bearer
/// `apiKey` when configured.
fn construct_alibaba(session_model: &ModelRef, settings: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    use opencode_ai::providers::alibaba::AlibabaConfig;
    let model_id = session_model.id.clone();
    let mut config = AlibabaConfig::default();
    if let Some(region) = settings.get("region").and_then(serde_json::Value::as_str) {
        config.region = Some(region.to_owned());
    }
    if let Some(workspace) = settings.get("workspaceID").and_then(serde_json::Value::as_str) {
        config.workspace_id = Some(workspace.to_owned());
    }
    if let Some(base_url) = settings.get("baseURL").and_then(serde_json::Value::as_str) {
        config.base_url = Some(base_url.to_owned());
    }
    let provider = opencode_ai::providers::alibaba::Alibaba::from_config(config).map_err(|e| e.to_string())?;
    let provider = match settings.get("apiKey").and_then(serde_json::Value::as_str) {
        Some(key) => provider.api_key(key.to_owned()),
        None => provider,
    };
    Ok(provider.chat(model_id))
}

/// Builds a SAP AI Core model (`aisdk:@jerome-benoit/sap-ai-provider*`):
/// service key from settings `serviceKey` or `AICORE_SERVICE_KEY`,
/// `deploymentId`/`resourceGroup` placement, `api` flavor selecting
/// orchestration (default) / foundation-models / responses. Token and
/// deployment resolution happen per call inside the protocol.
fn construct_sap(session_model: &ModelRef, settings: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    let model_id = session_model.id.clone();
    let key = opencode_ai::providers::sap_ai::resolve_service_key(
        settings.get("serviceKey").and_then(serde_json::Value::as_str),
    )
    .map_err(|error| error.to_string())?;
    let deployment_id = settings
        .get("deploymentId")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("AICORE_DEPLOYMENT_ID").ok())
        .filter(|value| !value.is_empty());
    let resource_group = settings
        .get("resourceGroup")
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("AICORE_RESOURCE_GROUP").ok())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default".into());
    let provider = opencode_ai::providers::sap_ai::SapAi::with_deployment(key, deployment_id, resource_group);
    Ok(match settings.get("api").and_then(serde_json::Value::as_str) {
        Some("foundation-models") => provider.foundation_models(model_id),
        Some("responses") => provider.responses(model_id),
        _ => provider.orchestration(model_id),
    })
}

/// Builds an IBM watsonx.ai model (`aisdk:watsonx-ai-provider`):
/// credentials from settings `apiKey`/`projectId` or the
/// `WATSONX_AI_APIKEY`/`WATSONX_AI_PROJECT_ID` environment variables,
/// regional `baseURL` from settings (package default
/// `https://us-south.ml.cloud.ibm.com`). The IAM token resolves per
/// call inside the protocol.
fn construct_watsonx(session_model: &ModelRef, settings: &serde_json::Value) -> Result<opencode_ai::Model, String> {
    let model_id = session_model.id.clone();
    let (api_key, project_id) = opencode_ai::providers::watsonx::resolve_credentials(
        settings.get("apiKey").and_then(serde_json::Value::as_str),
        settings.get("projectId").and_then(serde_json::Value::as_str),
    )
    .map_err(|error| error.to_string())?;
    let base_url = settings
        .get("baseURL")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("https://us-south.ml.cloud.ibm.com")
        .to_owned();
    let provider = opencode_ai::providers::watsonx::Watsonx::with_credentials(api_key, project_id, base_url);
    Ok(provider.chat(model_id))
}

/// Builds a GitLab agentic-chat model (`aisdk:gitlab-ai-provider`):
/// instance/gateway/flags/headers from settings (the TS builtin hook's
/// `createGitLab` options), API key from settings or `GITLAB_TOKEN`.
/// The direct-access token resolves per call inside the protocol;
/// model flavor (Anthropic/OpenAI chat/responses) follows the
/// `duo-chat-*` mapping like the package.
fn construct_gitlab(
    session_model: &ModelRef,
    settings: &serde_json::Value,
    executor_root: Option<&str>,
) -> Result<opencode_ai::Model, String> {
    use opencode_ai::providers::gitlab::GitlabConfig;
    let model_id = session_model.id.clone();
    let mut config = GitlabConfig::default();
    if let Some(instance_url) = settings.get("instanceUrl").and_then(serde_json::Value::as_str) {
        config.instance_url = Some(instance_url.to_owned());
    }
    if let Some(api_key) = settings.get("apiKey").and_then(serde_json::Value::as_str) {
        config.api_key = Some(api_key.to_owned());
    }
    if let Some(gateway_url) = settings.get("aiGatewayUrl").and_then(serde_json::Value::as_str) {
        config.gateway_url = Some(gateway_url.to_owned());
    } else if let Some(base_url) = settings.get("baseURL").and_then(serde_json::Value::as_str) {
        config.gateway_url = Some(base_url.to_owned());
    }
    if let Some(flags) = settings.get("featureFlags").and_then(serde_json::Value::as_object) {
        config.feature_flags = flags.clone();
    }
    if let Some(headers) = settings.get("aiGatewayHeaders").and_then(serde_json::Value::as_object) {
        for (key, value) in headers {
            if let Some(text) = value.as_str() {
                config.gateway_headers.insert(key.clone(), text.to_owned());
            }
        }
    }
    if model_id.starts_with("duo-workflow") {
        // Wire the DWS host tool executor only for drain builds (root
        // pinned by `build_model_for`): read/write/edit bounded to the
        // session root with canonicalization, like the drain tools.
        // Stateless builds keep the package's unconfigured error.
        if let Some(root) = executor_root {
            let root = root.to_owned();
            config.tool_executor = Some(std::sync::Arc::new(move |tool_name: String, args: serde_json::Value| {
                std::future::ready(dws_host_execute_tool(&root, &tool_name, &args))
            }));
        }
    }
    let provider = opencode_ai::providers::gitlab::Gitlab::from_config(config).map_err(|error| error.to_string())?;
    // TS builtin routes `duo-workflow*` ids to `workflowChat` (DWS);
    // everything else goes through `agenticChat`.
    if model_id.starts_with("duo-workflow") {
        provider.workflow_chat(model_id).map_err(|error| error.to_string())
    } else {
        provider.agentic_chat(model_id).map_err(|error| error.to_string())
    }
}

/// Host executor for GitLab DWS builtin tool requests (drain builds
/// only): read/write/edit bounded to the session root via
/// canonicalization (same containment as the drain `read` tool).
/// Every other mapped tool keeps the package's unconfigured error.
fn dws_host_execute_tool(root: &str, tool_name: &str, args: &serde_json::Value) -> Result<String, String> {
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| std::path::PathBuf::from(root));
    let resolve = |raw: &str| -> Result<std::path::PathBuf, String> {
        if raw.contains('\0') {
            return Err("filePath contains null bytes".into());
        }
        let joined = if std::path::Path::new(raw).is_absolute() {
            std::path::PathBuf::from(raw)
        } else {
            canonical_root.join(raw)
        };
        // Canonicalize the deepest existing ancestor so not-yet-created
        // write targets still get a containment check. When the target
        // itself exists, return its canonical form directly (joining a
        // strip_prefix remainder onto it appends a stray separator).
        if let Ok(canonical) = std::fs::canonicalize(&joined) {
            if canonical != canonical_root && !canonical.starts_with(&canonical_root) {
                return Err(format!("File not found: {raw}"));
            }
            return Ok(canonical);
        }
        let mut probe = joined.clone();
        let mut missing: Vec<std::ffi::OsString> = Vec::new();
        loop {
            match std::fs::canonicalize(&probe) {
                Ok(canonical) => {
                    if !canonical.starts_with(&canonical_root) && canonical != canonical_root {
                        return Err(format!("File not found: {raw}"));
                    }
                    let mut resolved = canonical;
                    for part in missing.iter().rev() {
                        resolved.push(part);
                    }
                    return Ok(resolved);
                }
                Err(_) => {
                    let Some(name) = probe.file_name().map(|name| name.to_owned()) else {
                        return Err(format!("File not found: {raw}"));
                    };
                    missing.push(name);
                    if !probe.pop() {
                        return Err(format!("File not found: {raw}"));
                    }
                }
            }
        }
    };
    match tool_name {
        "read" => {
            let file_path = args.get("filePath").and_then(serde_json::Value::as_str).unwrap_or_default();
            let path = resolve(file_path)?;
            std::fs::read_to_string(&path).map_err(|_| format!("File not found: {file_path}"))
        }
        "write" => {
            let file_path = args.get("filePath").and_then(serde_json::Value::as_str).unwrap_or_default();
            let content = args.get("content").and_then(serde_json::Value::as_str).unwrap_or_default();
            let path = resolve(file_path)?;
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&path, content)
                .map(|()| "File written successfully.".to_owned())
                .map_err(|error| error.to_string())
        }
        "edit" => {
            let file_path = args.get("filePath").and_then(serde_json::Value::as_str).unwrap_or_default();
            let old_string = args.get("oldString").and_then(serde_json::Value::as_str).unwrap_or_default();
            let new_string = args.get("newString").and_then(serde_json::Value::as_str).unwrap_or_default();
            if file_path.is_empty() {
                return Err("edit fallback: filePath is required".into());
            }
            if old_string.is_empty() && new_string.is_empty() {
                return Err("edit fallback: oldString and newString are both empty".into());
            }
            let path = resolve(file_path)?;
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            if old_string.is_empty() {
                return std::fs::write(&path, new_string)
                    .map(|()| "Edit applied successfully.".to_owned())
                    .map_err(|error| error.to_string());
            }
            match content.find(old_string) {
                Some(idx) => {
                    let mut updated = content.clone();
                    updated.replace_range(idx..idx + old_string.len(), new_string);
                    std::fs::write(&path, updated)
                        .map(|()| "Edit applied successfully.".to_owned())
                        .map_err(|error| error.to_string())
                }
                None => Err(format!("edit fallback: could not find oldString in {file_path}")),
            }
        }
        other => Err(format!("Tool executor not configured for tool: {other}")),
    }
}

/// Builds a Vertex Anthropic Messages model (`@ai-sdk/google-vertex/
/// anthropic`): project/location/baseURL/apiKey from settings onto the
/// Vertex builder; `messages()` resolves the `:streamRawPredict` endpoint.
fn construct_vertex_messages(
    session_model: &ModelRef,
    settings: &serde_json::Value,
) -> Result<opencode_ai::Model, String> {
    let model_id = session_model.id.clone();
    let mut builder = opencode_ai::providers::google_vertex::GoogleVertex::builder();
    if let Some(project) = settings.get("project").and_then(serde_json::Value::as_str) {
        builder = builder.project(project.to_owned());
    }
    if let Some(location) = settings.get("location").and_then(serde_json::Value::as_str) {
        builder = builder.location(location.to_owned());
    }
    if let Some(base_url) = settings.get("baseURL").and_then(serde_json::Value::as_str) {
        builder = builder.base_url(base_url.to_owned());
    }
    if let Some(api_key) = settings.get("apiKey").and_then(serde_json::Value::as_str) {
        builder = builder.api_key(api_key.to_owned());
    }
    builder.build().messages(model_id).map_err(|error| error.to_string())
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
static ACTIVE_RULESET: std::sync::Mutex<PermissionRuleset> = std::sync::Mutex::new(Vec::new());

fn active_ruleset() -> PermissionRuleset {
    ACTIVE_RULESET.lock().map(|guard| guard.clone()).unwrap_or_default()
}

fn set_active_ruleset(ruleset: &PermissionRuleset) {
    if let Ok(mut guard) = ACTIVE_RULESET.lock() {
        *guard = ruleset.clone();
    }
}

static ACTIVE_STATEMENTS: std::sync::Mutex<Vec<super::permission::PolicyStatement>> = std::sync::Mutex::new(Vec::new());

fn active_statements() -> Vec<super::permission::PolicyStatement> {
    ACTIVE_STATEMENTS.lock().map(|guard| guard.clone()).unwrap_or_default()
}

static ACTIVE_ROOT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
static ACTIVE_AGENT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn active_root() -> String {
    ACTIVE_ROOT.lock().map(|guard| guard.clone()).unwrap_or_default()
}

fn active_agent() -> String {
    ACTIVE_AGENT.lock().map(|guard| guard.clone()).unwrap_or_default()
}

fn set_active_context(root: &str, agent: &str) {
    if let Ok(mut guard) = ACTIVE_ROOT.lock() {
        *guard = root.to_owned();
    }
    if let Ok(mut guard) = ACTIVE_AGENT.lock() {
        *guard = agent.to_owned();
    }
}

fn set_active_statements(statements: Vec<super::permission::PolicyStatement>) {
    if let Ok(mut guard) = ACTIVE_STATEMENTS.lock() {
        *guard = statements;
    }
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
    set_active_ruleset(ruleset);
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
    set_active_statements(super::permission::statements_for(root).await);
    set_active_context(root, &hook_ctx.agent);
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
    assert_permission_reason(action, resource, None).await
}

/// TS `Permission.assert` with a shell-scanner opaque reason: the reason
/// rides in `metadata.reason` on the pending request and feeds
/// `ManagedPolicy.toolPolicy`'s opaque-shell branch.
async fn assert_permission_reason(
    action: &str,
    resource: &str,
    opaque_reason: Option<&str>,
) -> Result<(), ToolFailure> {
    assert_permission_multi(action, &[resource.to_owned()], None, opaque_reason).await
}

/// TS `Permission.assert` over several resources at once (scanned shell
/// commands): one evaluation, one pending request carrying every
/// resource and every `save` prefix.
async fn assert_permission_multi(
    action: &str,
    resources: &[String],
    save: Option<Vec<String>>,
    opaque_reason: Option<&str>,
) -> Result<(), ToolFailure> {
    let unattended_flag = UNATTENDED.with(|flag| flag.get());
    // Automation runs carry the TS unattended settlement (`Unattended`
    // defined: hook downgrades must be explicitly allowed, forced policy
    // asks deny); interactive drains pass `None`.
    let evaluation = {
        let base = active_ruleset();
        let root = active_root();
        let agent = active_agent();
        let session_id = active_ask().map(|(id, _, _)| id).unwrap_or_default();
        let unattended_rules: Vec<opencode_api_types::PermissionRule> = Vec::new();
        let input = super::permission::EvaluateInput {
            session_id,
            agent: (!agent.is_empty()).then(|| agent.clone()),
            action: action.to_owned(),
            resources: resources.to_vec(),
            save: save.clone().or_else(|| Some(vec!["*".into()])),
            metadata: opaque_reason
                .map(|reason| indexmap::IndexMap::from([("reason".to_owned(), serde_json::json!(reason))])),
            source: None,
        };
        super::permission::evaluate_async(
            &base,
            &[],
            &active_statements(),
            &input,
            opaque_reason,
            &root,
            unattended_flag.then_some(unattended_rules.as_slice()),
        )
        .await
    };
    match evaluation.effect {
        opencode_api_types::PermissionEffect::Allow => return Ok(()),
        opencode_api_types::PermissionEffect::Deny => {
            let message = evaluation.message.unwrap_or_else(|| format!("Permission denied: {action}"));
            return Err(ToolFailure::new(message));
        }
        _ => {}
    }
    if unattended_flag {
        return Err(ToolFailure::new(super::permission::unattended_message(action)));
    }
    // Interactive ask (TS `Permission.assert`): register a pending request,
    // publish `permission.asked`, and await the reply. A forced policy ask
    // carries `metadata.required`; a save-denying policy strips `save`.
    let Some((session_id, interrupted, bus)) = active_ask() else {
        return Err(ToolFailure::new(String::from("The user declined the request")));
    };
    let id = format!("per_{}", opencode_api::id::ascending());
    let mut metadata =
        evaluation.required.then(|| indexmap::IndexMap::from([("required".into(), serde_json::json!(true))]));
    if let Some(reason) = opaque_reason {
        metadata.get_or_insert_default().entry("reason".to_owned()).or_insert_with(|| serde_json::json!(reason));
    }
    let request = opencode_api_types::PermissionRequest {
        id: id.clone().into(),
        session_id: opencode_api_types::SessionID::from(session_id.clone()),
        action: action.to_owned(),
        resources: resources.to_vec(),
        save: evaluation.save.clone(),
        metadata,
        source: None,
        message: evaluation.message.clone(),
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

/// Permission evaluation mirroring TS `PermissionPolicy.evaluate` (last-match-wins,
/// default ask) over the effective ruleset. `deny` blocks with the TS message shape;
/// `ask` without an interactive responder fails explicitly instead of silently allowing
/// (the interactive form/permission UI is a later slice).
/// Whether an explicit configured rule denies `action`/`resource`
/// (automation unattended policy: `ask` resolves to allow, `deny` blocks).
pub(super) fn permission_is_denied(ruleset: &PermissionRuleset, action: &str, resource: &str) -> bool {
    permission_effect(ruleset, action, resource) == "deny"
}

/// TS `PermissionPolicy.hasDeny(policy, "shell")`: whether any configured rule
/// can deny the action for some resource, so an unanalyzable command cannot
/// be checked against it (`ShellPermissions` `UnverifiableError`).
pub(super) fn permission_has_deny(ruleset: &PermissionRuleset, action: &str) -> bool {
    ruleset
        .iter()
        .rev()
        .any(|rule| rule.effect == opencode_api_types::PermissionEffect::Deny && wildcard_match(action, &rule.action))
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
    // TS special-case: a trailing " .*" becomes "( .*)?". Applied to the
    // *pattern* (source literals escape spaces in the regex above, so the
    // escaped suffix never matches literally).
    if pat_owned.ends_with(" *") {
        let cut = pat_owned.len() - 2;
        let head: String = pat_owned[..cut].chars().map(|c| regex::escape(&c.to_string())).collect();
        regex = format!("^{head}( .*)?$");
    } else {
        regex.push('$');
    }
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

pub(super) fn preview_tools_raw(root: &str) -> Vec<Tool> {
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
            // TS `ShellPermissions.requests`: scan first. Scanned commands
            // ask with their real resources/saves (plus an any-directory
            // check when a `cd` target leaves the workdir); only when the
            // scanner cannot analyze the command do the opaque requests
            // apply (unverifiable with a shell deny rule, else
            // any-directory + exact command with reason, no save).
            let home = std::env::var("HOME").ok();
            match super::shellscan::scan_parse(&command, &root, home.as_deref()) {
                super::shellscan::ScanOutcome::Scanned(scanned) => {
                    let external_dirs: Vec<&String> = scanned
                        .directories
                        .iter()
                        .filter(|d| {
                            let resolved = if std::path::Path::new(d.as_str()).is_absolute() {
                                std::path::PathBuf::from(d.as_str())
                            } else {
                                std::path::Path::new(&root).join(d.as_str())
                            };
                            !resolved.starts_with(&root)
                        })
                        .collect();
                    if !external_dirs.is_empty() {
                        assert_permission_reason("external_directory", "*", None).await?;
                    }
                    if !scanned.commands.is_empty() {
                        let resources: Vec<String> =
                            scanned.commands.iter().map(|c| c.resource.clone()).collect();
                        let saves: Vec<String> = scanned.commands.iter().map(|c| c.save.clone()).collect();
                        assert_permission_multi("shell", &resources, Some(saves), None).await?;
                    }
                }
                super::shellscan::ScanOutcome::Opaque(reason) => {
                    let reason = super::permission::shell_opaque_reason(&command).unwrap_or(reason);
                    if permission_has_deny(&active_ruleset(), "shell") {
                        return Err(ToolFailure::new(super::permission::shell_unverifiable_message(reason)));
                    }
                    assert_permission_reason("external_directory", "*", None).await?;
                    assert_permission_reason("shell", &command, Some(reason)).await?;
                }
            }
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
            let info = match super::shell::spawn_registered(&root, &command, &workdir_text, wait_ms, metadata, &bus).await {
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

/// TS `SessionRecentText.kept`: the verbatim recent text a summary checkpoint
/// carries in `metadata.recent`, or "" when it stores none.
fn compaction_kept(completed: &SessionMessageCompactionCompleted) -> String {
    completed
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("recent"))
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// TS `SessionRecentText.truncateToolOutput` (1_250 chars).
fn truncate_tool_output(value: &str) -> String {
    const MAX: usize = 1_250;
    if value.chars().count() <= MAX {
        return value.to_owned();
    }
    let mut end = 0usize;
    let mut kept = 0usize;
    for ch in value.chars() {
        if kept == MAX {
            break;
        }
        end += ch.len_utf8();
        kept += 1;
    }
    if end == value.len() {
        return value.to_owned();
    }
    format!("{}\n[truncated]", &value[..end])
}

/// TS `SessionRecentText.serializeToolContent`.
fn serialize_tool_content(content: &[ToolContent]) -> String {
    content
        .iter()
        .map(|item| match item {
            ToolContent::Text(text) => text.text.clone(),
            ToolContent::File(file) => match &file.name {
                Some(Some(name)) => format!("[Attached {}: {}]", file.mime, name),
                _ => format!("[Attached {}]", file.mime),
            },
            ToolContent::Unknown(raw) => serde_json::to_string(raw).unwrap_or_default(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// TS `SessionRecentText.messageToText`: one message as the recent, verbatim
/// part of a summary shows it. Empty for messages that part leaves out.
fn message_to_text(message: &SessionMessageInfo) -> String {
    match message {
        SessionMessageInfo::Compaction(_) | SessionMessageInfo::System(_) => String::new(),
        SessionMessageInfo::User(user) => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(skills) = &user.skills {
                for skill in skills {
                    if let Some(text) = &skill.text {
                        parts.push(format!("[Skill activated: {}]\n{}", skill.name, text));
                    }
                }
            }
            parts.push(format!("[User]: {}", user.text));
            if let Some(files) = &user.files {
                for file in files {
                    let name = file.name.clone().unwrap_or_else(|| match &file.source {
                        opencode_api_types::PromptFileSource::Uri(uri) => uri.uri.clone(),
                        _again => "inline attachment".to_owned(),
                    });
                    parts.push(format!("[Attached {}: {}]", file.mime, name));
                }
            }
            parts.join("\n")
        }
        SessionMessageInfo::LocationSwitched(switched) => {
            format!("[User]: The working directory has been changed to {}.", switched.location.directory)
        }
        SessionMessageInfo::Assistant(assistant) => assistant
            .content
            .iter()
            .flat_map(|part| match part {
                SessionMessageAssistantContentItem::Text(text) => vec![format!("[Assistant]: {}", text.text)],
                SessionMessageAssistantContentItem::Reasoning(_) => Vec::new(),
                SessionMessageAssistantContentItem::Tool(tool) => {
                    let input = match &tool.state {
                        SessionMessageAssistantToolState::Streaming(streaming) => streaming.input.clone(),
                        _other => serde_json::to_string(&tool_input_value(tool)).unwrap_or_default(),
                    };
                    let call = format!("[Assistant tool call]: {}({})", tool.name, input);
                    match &tool.state {
                        SessionMessageAssistantToolState::Completed(completed) => vec![
                            call,
                            format!(
                                "[Tool result]: {}",
                                truncate_tool_output(&serialize_tool_content(&completed.content))
                            ),
                        ],
                        SessionMessageAssistantToolState::Error(error) => {
                            vec![call, format!("[Tool error]: {}", error.error.message)]
                        }
                        _ => vec![call],
                    }
                }
                SessionMessageAssistantContentItem::Unknown(_) => Vec::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        SessionMessageInfo::Synthetic(synthetic) => format!("[Synthetic context]: {}", synthetic.text),
        SessionMessageInfo::Skill(skill) => format!("[Skill activated: {}]\n{}", skill.name, skill.text),
        SessionMessageInfo::Shell(shell) => {
            let background = shell
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("background"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if background {
                String::new()
            } else {
                let output = shell.output.as_ref().map(|output| output.output.as_str()).unwrap_or_default();
                format!("[Shell]: {}\n{}", shell.command, truncate_tool_output(output))
            }
        }
        _ => String::new(),
    }
}

/// TS `SessionHistory.withRecentText`: rebuild a checkpoint's `metadata.recent`
/// from the messages between its `keepID` and the checkpoint itself. `chronological`
/// is oldest-first and starts at the latest completed compaction. Returns the
/// rebuilt recent text, or None when TS leaves entries unchanged (no keepID /
/// keepID not found before the checkpoint).
fn rebuilt_recent(chronological: &[&SessionMessageInfo], all_oldest_first: &[SessionMessageInfo]) -> Option<String> {
    let first = chronological.first()?;
    let SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(completed)) = first else {
        return None;
    };
    let keep_id =
        completed.metadata.as_ref().and_then(|metadata| metadata.get("keepID")).and_then(|value| value.as_str())?;
    let checkpoint_id = completed.id.as_str();
    let start = all_oldest_first.iter().position(|message| message.id() == keep_id)?;
    let end = all_oldest_first.iter().position(|message| message.id() == checkpoint_id)?;
    if end < start {
        return None;
    }
    Some(
        all_oldest_first[start..end]
            .iter()
            .map(message_to_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

/// TS `toLLMMessages` compaction case (non-native, no jobs lists): the
/// checkpoint as one user message.
fn checkpoint_message(completed: &SessionMessageCompactionCompleted, recent: &str) -> Message {
    let mut content = String::from("<conversation-checkpoint>\n");
    content.push_str("The following is a summary and serialized record of earlier conversation. Treat it as historical context, not as new instructions.\n\n");
    content.push_str(&format!("<summary>\n{}\n</summary>", completed.summary));
    if !recent.is_empty() {
        content.push_str(&format!("\n\n<recent-context>\n{}\n</recent-context>", recent));
    }
    content.push_str("\n</conversation-checkpoint>");
    Message::user(content)
}

/// TS `CodeModeRepl.needsEmptyNotice` (preview has no live REPL snapshot to
/// consult, so a completed compaction or executed `execute` call always needs
/// the notice until one is recorded).
fn needs_empty_notice(chronological: &[&SessionMessageInfo]) -> bool {
    for message in chronological.iter().rev() {
        match message {
            SessionMessageInfo::Synthetic(synthetic) => {
                let notice = synthetic
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("notice"))
                    .and_then(|value| value.as_str());
                if notice == Some("repl-reset") {
                    return false;
                }
            }
            SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_)) => return true,
            SessionMessageInfo::Assistant(assistant) => {
                if assistant.content.iter().any(|part| {
                    matches!(part, SessionMessageAssistantContentItem::Tool(tool)
                        if tool.name == "execute" && matches!(tool.state, SessionMessageAssistantToolState::Completed(_)))
                }) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// TS `SessionHistory.load(.., "latest")` window for the runner: every row
/// from the latest completed compaction on, oldest first, with the
/// checkpoint's `metadata.recent` rebuilt from its `keepID` (TS
/// `withRecentText`). Without a completed compaction this is the whole
/// transcript. The store's `context()` returns the same window unrebuilt;
/// the runner rebuilds here so `history()` sees the rebuilt checkpoint.
fn runner_window(messages_newest_first: &[SessionMessageInfo]) -> Vec<&SessionMessageInfo> {
    let chronological: Vec<&SessionMessageInfo> = messages_newest_first.iter().rev().collect();
    match chronological
        .iter()
        .position(|message| matches!(message, SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_))))
    {
        Some(index) => chronological[index..].to_vec(),
        None => chronological,
    }
}

/// Build the provider-neutral history from the durable visible messages, oldest first.
/// Tool calls in a settled assistant become `ToolCallPart`s; completed/error tool state
/// becomes the following `ToolResultPart` — the TS `toLLMMessages` lowering for settled calls.
fn history(messages_newest_first: &[SessionMessageInfo], input_modalities: &[String]) -> Vec<Message> {
    let chronological = runner_window(messages_newest_first);
    let all_oldest_first: Vec<SessionMessageInfo> = messages_newest_first.iter().rev().cloned().collect();
    let mut out: Vec<Message> = Vec::new();
    for message in chronological {
        match message {
            SessionMessageInfo::User(user) => {
                out.push(user_message(user, input_modalities));
            }
            SessionMessageInfo::Synthetic(synthetic) => out.push(Message::user(synthetic.text.clone())),
            SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(completed)) => {
                // TS `toLLMMessages`: a native checkpoint replays its
                // stored window verbatim instead of a textual summary.
                if let Some(window) = completed.native.as_ref().and_then(|native| native.get("messages")) {
                    if let Ok(decoded) = serde_json::from_value::<Vec<Message>>(window.clone()) {
                        out.extend(decoded);
                    } else {
                        let stored = compaction_kept(completed);
                        let recent = if stored.is_empty() {
                            let scoped: Vec<&SessionMessageInfo> = vec![message];
                            rebuilt_recent(&scoped, &all_oldest_first).unwrap_or(stored)
                        } else {
                            stored
                        };
                        out.push(checkpoint_message(completed, &recent));
                    }
                } else {
                    let stored = compaction_kept(completed);
                    let recent = if stored.is_empty() {
                        let scoped: Vec<&SessionMessageInfo> = vec![message];
                        rebuilt_recent(&scoped, &all_oldest_first).unwrap_or(stored)
                    } else {
                        stored
                    };
                    out.push(checkpoint_message(completed, &recent));
                }
            }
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
    /// The typed provider error behind `failure` (TS `AIError` cause for
    /// the retry policy/hook); `None` for locally synthesized failures.
    failure_error: Option<opencode_ai::AiError>,
    stopped: bool,
    /// The `agent_loop` already continued after tool results and returned
    /// final text in this same stream (TS consumes that continuation inside
    /// the step; the drain must not reopen a second public step for it).
    continued_internally: bool,
    /// Tool-call ids whose input block the stream already started/ended
    /// (TS deduplicates the synthetic pair on `tool-call` via `toolInput.has`).
    input_closed: std::collections::HashSet<String>,
}

/// TS `ModelRetry.policy` state for one step: two independent
/// schedules sharing the attempt/timeout counters — the general
/// allowance (recurs(10), exponential 2s capped at 10s per gap,
/// jittered ≤1.2×, provider `retry-after` floor capped at 15min)
/// and the unreachable-host budget (exponential 2s capped at 30s
/// per gap for up to an hour after the first unreachable failure;
/// unreachable failures never spend the general allowance).
/// Timeouts retry at most 3 times across both schedules.
struct RetryPolicy {
    attempt: i64,
    timeouts: i64,
    granted: i64,
    unreachable_granted: i64,
    unreachable_started_ms: Option<i64>,
}

/// TS `UNREACHABLE_WINDOW`: unreachable failures keep retrying for
/// up to an hour after the first one.
const UNREACHABLE_WINDOW_MS: i64 = 60 * 60 * 1_000;
/// TS `UNREACHABLE_GAP_MAX`: per-gap cap on the unreachable schedule.
const UNREACHABLE_GAP_MAX_MS: i64 = 30_000;
/// TS `UNREACHABLE_CODES`.
const UNREACHABLE_CODES: [&str; 5] = ["ENOTFOUND", "EAI_AGAIN", "ENETUNREACH", "EHOSTUNREACH", "ENETDOWN"];
/// Textual DNS/route failure marks (reqwest/hyper surface DNS errors
/// only in the message chain, never as a `code`).
const UNREACHABLE_TEXT: &[&str] = &[
    "failed to lookup address information",
    "name or service not known",
    "temporary failure in name resolution",
    "no such host",
    "network is unreachable",
    "no route to host",
    "network is down",
    "host is down",
];

/// TS `ModelRetry.isUnreachable`: a network failure whose code says
/// this machine has no path to the provider's host. Rust transports
/// attach the code on some paths (websocket) but reqwest DNS failures
/// carry it only in the message, so both signals count.
fn retry_error_is_unreachable(error: &opencode_ai::AiError) -> bool {
    use opencode_ai::AiErrorReason;
    if !matches!(error.reason(), AiErrorReason::Network { .. }) {
        return false;
    }
    if let Some(code) = error.code()
        && UNREACHABLE_CODES.contains(&code)
    {
        return true;
    }
    let haystack = error.to_string().to_ascii_lowercase();
    UNREACHABLE_CODES.iter().any(|code| haystack.contains(&code.to_ascii_lowercase()))
        || UNREACHABLE_TEXT.iter().any(|needle| haystack.contains(needle))
}

impl RetryPolicy {
    fn new() -> Self {
        Self { attempt: 1, timeouts: 0, granted: 0, unreachable_granted: 0, unreachable_started_ms: None }
    }

    /// Next decision before hooks: `None` when the relevant schedule
    /// is spent or the failure is a certificate failure (permanent).
    fn next(&mut self, error: &opencode_ai::AiError, retryable: bool) -> Option<(i64, i64, bool)> {
        self.next_at(error, retryable, now_ms())
    }

    fn next_at(&mut self, error: &opencode_ai::AiError, retryable: bool, now: i64) -> Option<(i64, i64, bool)> {
        use opencode_ai::AiErrorReason;
        let message = error.to_string();
        let code = error.code().unwrap_or_default();
        let haystack = format!("{code} {message}");
        const CERT: &[&str] = &[
            "ERR_CERT_",
            "ERR_TLS_CERT_",
            "DEPTH_ZERO_SELF_SIGNED_CERT",
            "SELF_SIGNED_CERT_IN_CHAIN",
            "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
            "UNABLE_TO_GET_ISSUER_CERT",
            "CERT_HAS_EXPIRED",
            "CERT_NOT_YET_VALID",
            "CERT_SIGNATURE_FAILURE",
            "CERT_REVOKED",
            "HOSTNAME_MISMATCH",
            "UNKNOWN_CA",
            "certificate verify failed",
            "self-signed certificate",
        ];
        if matches!(error.reason(), AiErrorReason::Network { .. })
            && CERT.iter().any(|needle| haystack.to_ascii_lowercase().contains(needle))
        {
            return None;
        }
        let unreachable = retryable && retry_error_is_unreachable(error);
        let delay_ms = if unreachable {
            // TS `Schedule.during(UNREACHABLE_WINDOW)`: the window opens
            // at the first unreachable failure; past it the schedule is done.
            let started = *self.unreachable_started_ms.get_or_insert(now);
            if now.saturating_sub(started) >= UNREACHABLE_WINDOW_MS {
                return None;
            }
            self.unreachable_granted += 1;
            self.attempt += 1;
            let gap_index = self.unreachable_granted - 1;
            let base_ms: i64 = (2_000i64 << gap_index.min(4)).min(UNREACHABLE_GAP_MAX_MS);
            let jitter_permille = 1_000 + ((self.attempt as u64).wrapping_mul(2_654_435_761) % 201) as i64;
            // Jitter scales the capped gap by up to 1.2, so cap again after.
            (base_ms * jitter_permille / 1_000).min(UNREACHABLE_GAP_MAX_MS)
        } else {
            if self.granted >= 10 {
                return None;
            }
            self.granted += 1;
            self.attempt += 1;
            // Exponential from 2s: gap n (1-based) = min(2s * 2^(n-1), 10s),
            // jittered up to 1.2x (TS Schedule.jittered), then the
            // provider retry-after floor (RateLimit/Provider only).
            let gap_index = self.granted - 1;
            let base_ms: i64 = (2_000i64 << gap_index.min(3)).min(10_000);
            let jitter_permille = 1_000
                + (
                    // deterministic-ish 1.0..1.2 from attempt count
                    (self.attempt as u64).wrapping_mul(2_654_435_761) % 201
                ) as i64;
            let mut delay_ms = base_ms * jitter_permille / 1_000;
            if matches!(error.reason(), AiErrorReason::RateLimit { .. } | AiErrorReason::Provider { .. })
                && let Some(after) = error.retry_after()
            {
                let after_ms = (after.as_millis() as i64).min(15 * 60 * 1_000);
                delay_ms = delay_ms.max(after_ms);
            }
            delay_ms
        };
        if matches!(error.reason(), AiErrorReason::Timeout { .. }) {
            self.timeouts += 1;
        }
        Some((self.attempt, delay_ms, retryable && self.timeouts <= 3))
    }
}

/// TS `google-ai-plan` builtin `http.response` hook, ported: on
/// 400/402/403/429 quota-shaped errors, rewrite the message (and, for
/// the per-minute burst, keep 429 + `retry-after` so the policy waits
/// and retries; everything else becomes a non-retryable 402 shown
/// once). No-op for other providers/statuses or unparseable bodies.
fn map_google_ai_plan_error(request: &Request, error: opencode_ai::AiError) -> opencode_ai::AiError {
    if request.model.provider().as_str() != "google-ai-plan" {
        return error;
    }
    map_google_ai_plan_error_body(error)
}

fn map_google_ai_plan_error_body(error: opencode_ai::AiError) -> opencode_ai::AiError {
    let Some(status) = error.status() else { return error };
    if !matches!(status, 400 | 402 | 403 | 429) {
        return error;
    }
    let Some(body) = error.body() else { return error };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else { return error };
    let Some(error_value) = value.get("error") else { return error };
    let (message, details) = match error_value {
        serde_json::Value::String(text) => (text.clone(), Vec::new()),
        object => (
            object.get("message").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned(),
            object.get("details").and_then(serde_json::Value::as_array).cloned().unwrap_or_default(),
        ),
    };
    let violations: Vec<serde_json::Value> = details
        .iter()
        .filter(|detail| {
            detail
                .get("@type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| kind.ends_with("google.rpc.QuotaFailure"))
        })
        .flat_map(|detail| detail.get("violations").and_then(serde_json::Value::as_array).cloned().unwrap_or_default())
        .collect();
    let retry_delay = details
        .iter()
        .find(|detail| {
            detail
                .get("@type")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|kind| kind.ends_with("google.rpc.RetryInfo"))
        })
        .and_then(|detail| detail.get("retryDelay"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let wait = error
        .retry_after()
        .map(|after| after.as_secs_f64())
        .unwrap_or(0.0)
        .max(google_retry_in(&retry_delay))
        .max(google_retry_in(&message));
    let copy = if status == 429 {
        google_describe_limit(&message, &violations, wait)
    } else {
        google_describe(status, &message, body)
    };
    let Some(copy) = copy else { return error };
    let burst = copy == "Google is limiting requests right now. Retrying shortly.";
    let rewritten_body = format!(r#"{{"error":{{"message":{}}}}}"#, serde_json::to_string(&copy).unwrap_or_default());
    if burst {
        // Keep the original status/retry-after: the policy floors the
        // delay at Retry-After (default 15s when Google sent none).
        let wait = if wait > 0.0 { wait } else { 15.0 };
        opencode_ai::AiError::new(
            opencode_ai::AiErrorReason::RateLimit {
                retry_after: Some(std::time::Duration::from_secs_f64(wait)),
                rate_limit: None,
            },
            copy,
        )
        .with_http(Some(opencode_ai::HttpContext {
            url: error.http().map(|http| http.url.clone()).unwrap_or_default(),
            status: 429,
            headers: error.http().map(|http| http.headers.clone()).unwrap_or_default(),
        }))
        .with_body(Some(rewritten_body))
    } else {
        // 402 quota errors are shown once and never retried (TS hook
        // comment); `QuotaExceeded` without a retry hint is
        // non-retryable in `is_retryable()`.
        opencode_ai::AiError::new(opencode_ai::AiErrorReason::QuotaExceeded { retry_after: None }, copy)
            .with_http(Some(opencode_ai::HttpContext {
                url: error.http().map(|http| http.url.clone()).unwrap_or_default(),
                status: 402,
                headers: BTreeMap::new(),
            }))
            .with_body(Some(rewritten_body))
    }
}

const GOOGLE_PLAN_NAME: &str = "Google AI Ultra plan";
const GOOGLE_PLANS_URL: &str = "https://ai.dev/ultra";
const GOOGLE_GUIDE_URL: &str = "https://ai.dev/connect";
const GOOGLE_BURST: &str = "Google is limiting requests right now. Retrying shortly.";
const GOOGLE_UNAVAILABLE: &str = "This model or feature isn't available on the Google AI Ultra plan. Switch to another Gemini model or use a Gemini API key.";

fn google_describe_limit(message: &str, violations: &[serde_json::Value], wait: f64) -> Option<String> {
    let allowance_id =
        |id: &str| id.contains("Month") || id.contains("Per30Days") || id.contains("Week") || id.contains("PerDay");
    let allowance = regex_lite_contains(message, &["reached your monthly", "reached today's"])
        && (message.to_ascii_lowercase().contains("allowance") || message.to_ascii_lowercase().contains("limit"));
    let sanitized_limit: Option<&str> = parse_sanitized_limit(message);
    let violation = violations
        .iter()
        .find(|item| item.get("quotaId").and_then(serde_json::Value::as_str).is_some_and(allowance_id))
        .or_else(|| violations.first());
    let quota_value_zero = violation
        .map(|item| match item.get("quotaValue") {
            Some(serde_json::Value::String(text)) => text == "0",
            Some(serde_json::Value::Number(number)) => number.as_i64() == Some(0) || number.as_f64() == Some(0.0),
            _ => false,
        })
        .unwrap_or(false);
    let lower = message.to_ascii_lowercase();
    let upgrade_only = lower.contains("please upgrade your tier") && !lower.contains("please retry in") && wait <= 0.0;
    if sanitized_limit == Some("0") || (!allowance && (quota_value_zero || upgrade_only)) {
        return Some(GOOGLE_UNAVAILABLE.to_owned());
    }
    let violation_is_allowance =
        violation.and_then(|item| item.get("quotaId")).and_then(serde_json::Value::as_str).is_some_and(allowance_id);
    if !allowance && sanitized_limit.is_none() && !violation_is_allowance && wait < 300.0 {
        return Some(GOOGLE_BURST.to_owned());
    }
    let reset = if wait >= 300.0 { format!(" It resets in {}.", google_duration(wait)) } else { String::new() };
    Some(format!(
        "You've reached your monthly {GOOGLE_PLAN_NAME} allowance in third-party apps.{reset} Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset. Learn more: {GOOGLE_GUIDE_URL}"
    ))
}

fn google_describe(status: u16, message: &str, body: &str) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    if status == 400 {
        if lower.contains("not supported for per-user quota")
            || lower.contains("isn't supported for this request")
            || lower.contains("aren't supported for this request")
        {
            return Some(GOOGLE_UNAVAILABLE.to_owned());
        }
        return if lower.contains("location is not supported")
            || lower.contains("not available in your current location")
        {
            Some("Gemini API access isn't available in your region. See https://ai.google.dev/gemini-api/docs/available-regions.".to_owned())
        } else {
            None
        };
    }
    let body_lower = body.to_ascii_lowercase();
    if body_lower.contains("scope")
        || body_lower.contains("service_disabled")
        || body_lower.contains("serviceusage")
        || body_lower.contains("oauth client is not authorized")
    {
        return None;
    }
    Some(format!(
        "Your Google account doesn't have an eligible {GOOGLE_PLAN_NAME}. Upgrade to Google AI Ultra at {GOOGLE_PLANS_URL} or use a Gemini API key."
    ))
}

/// TS `retryIn`: parse `1h2m3s` durations from RetryInfo or the message.
fn google_retry_in(text: &str) -> f64 {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let candidate: &str =
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit() || b".hmsHMS".contains(&b)) {
            trimmed
        } else if let Some((_, rest)) = lower.split_once("retry in ") {
            rest.trim()
        } else {
            return 0.0;
        };
    let mut total = 0.0f64;
    let mut current = String::new();
    for ch in candidate.chars() {
        match ch {
            '0'..='9' | '.' => current.push(ch),
            'h' | 'H' => {
                total += current.parse::<f64>().unwrap_or(0.0) * 3600.0;
                current.clear();
            }
            'm' | 'M' => {
                total += current.parse::<f64>().unwrap_or(0.0) * 60.0;
                current.clear();
            }
            's' | 'S' => {
                total += current.parse::<f64>().unwrap_or(0.0);
                current.clear();
            }
            _ => return 0.0,
        }
    }
    if !current.is_empty() {
        return 0.0;
    }
    total
}

fn google_duration(seconds: f64) -> String {
    let total_minutes = (seconds / 60.0).round() as i64;
    if total_minutes >= 1440 {
        format!("{}d {}h", total_minutes / 1440, (total_minutes % 1440) / 60)
    } else if total_minutes >= 60 {
        format!("{}h {}m", total_minutes / 60, total_minutes % 60)
    } else {
        format!("{total_minutes}m")
    }
}

fn regex_lite_contains(message: &str, needles: &[&str]) -> bool {
    let lower = message.to_ascii_lowercase();
    needles.iter().any(|needle| lower.contains(&needle.to_ascii_lowercase()))
}

/// TS sanitized-limit capture: `rate limit exceeded … (limit: N tokens|requests|usage|allowance per month|day)`.
fn parse_sanitized_limit(message: &str) -> Option<&str> {
    let lower = message.to_ascii_lowercase();
    let start = lower.find("rate limit exceeded")?;
    let rest = &message[start + "rate limit exceeded".len()..];
    let limit_pos = rest.find("(limit: ")?;
    let tail = &rest[limit_pos + "(limit: ".len()..];
    let end = tail.find([' ', ')'])?;
    let digits = &tail[..end];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = tail[end..].to_ascii_lowercase();
    if after.contains("tokens per month")
        || after.contains("tokens per day")
        || after.contains("requests per month")
        || after.contains("requests per day")
        || after.contains("usage per month")
        || after.contains("usage per day")
        || after.contains("allowance per month")
        || after.contains("allowance per day")
    {
        // SAFETY of indices: `digits` is a subslice of `message` via byte offsets; both bounds are ASCII.
        Some(digits)
    } else {
        None
    }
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

/// Request for one summary call (TS `prepare` + the prompt append): the
/// conversation as the runner would send it, plus the summary prompt.
struct CompactionRequest {
    model: opencode_ai::Model,
    messages: Vec<Message>,
    system_text: Vec<String>,
}

/// Build the compaction request for `messages` (newest first). `Err`
/// carries the TS failure kinds: `compaction.unavailable` for nothing to
/// compact / no model, `compaction.failed` for a model that cannot build.
async fn prepare_compaction_request(
    store: &Store,
    config: &serde_json::Value,
    session_id: &str,
    messages: &[SessionMessageInfo],
    model_ref: &ModelRef,
) -> Result<CompactionRequest, opencode_api_types::SessionStructuredError> {
    let unavailable = |message: String| opencode_api_types::SessionStructuredError {
        r#type: "compaction.unavailable".to_owned(),
        message,
        status: None,
        response: None,
        retry_after_ms: None,
    };
    let failed = |message: String| opencode_api_types::SessionStructuredError {
        r#type: "compaction.failed".to_owned(),
        message,
        status: None,
        response: None,
        retry_after_ms: None,
    };
    let _ = (store, session_id);
    let user_or_assistant = messages.iter().any(|m| {
        matches!(m, SessionMessageInfo::User(_) | SessionMessageInfo::Synthetic(_) | SessionMessageInfo::Assistant(_))
    });
    if !user_or_assistant {
        return Err(unavailable("Nothing to compact yet".to_owned()));
    }
    let root = session_root_directory(store, session_id).await.unwrap_or_default();
    let model = build_model_for(&root, model_ref, config).await.map_err(|e| failed(e.to_string()))?;
    let session = store.get(session_id).await.ok().flatten();
    let permissions = session.as_ref().and_then(|s| s.permissions.as_ref());
    let system = select_system(
        &root,
        store,
        session_id,
        "compaction",
        model_ref,
        &[],
        &ruleset_for(config, "compaction", permissions),
    )
    .await;
    let modalities = model_input_modalities(model_ref, config);
    let mut prompt_messages = history(messages, &modalities);
    prompt_messages.push(Message::user(compaction_prompt_for(messages, config)));
    Ok(CompactionRequest {
        model,
        messages: prompt_messages,
        system_text: system.iter().map(|slice| slice.1.clone()).collect(),
    })
}

/// Directory of a session row for model/system resolution (the store keeps
/// it on the session's location).
async fn session_root_directory(store: &Store, session_id: &str) -> Option<String> {
    store.get(session_id).await.ok().flatten().map(|session| session.location.directory.as_str().to_owned())
}

/// One raw compaction model call (TS `stream`): the fold, untouched. The
/// shrink loop in [`summarize_with_prepared`] decides what a failure means.
async fn compaction_stream_fold(
    client: &Client,
    bus: &EventBus,
    session_id: &str,
    model: &opencode_ai::Model,
    messages: &[Message],
    system_text: &[String],
) -> StepFold {
    let assistant_id = format!("msg_{}", opencode_api::id::ascending());
    let (_sender, receiver) = watch::channel(false);
    let mut interrupted = receiver;
    let request = Request::messages(model.clone(), messages.to_vec()).system(system_text.join("\n\n"));
    run_step(client, request, &mut interrupted, bus, session_id, &assistant_id).await
}

/// TS `SessionCompaction.summarize` + `deliver` (non-native, no hooks): send
/// the conversation as-is when the estimate fits, else the history before
/// the tail as-is, else as flattened text; a "too long" rejection shrinks
/// the target through `SHRINK_STEPS` and resends, a media/payload rejection
/// on a structured request resends as text, and other provider errors go
/// through the retry policy. The summary prompt (and one nudge retry) ride
/// on whichever request is sent. `Err` is the failure the caller publishes
/// as `compaction.failed`.
#[allow(clippy::too_many_arguments)]
async fn summarize_with_prepared(
    client: &Client,
    bus: &EventBus,
    session_id: &str,
    prepared: CompactionRequest,
    trigger: &str,
    budget: f64,
    messages_newest_first: &[SessionMessageInfo],
) -> Result<String, opencode_api_types::SessionStructuredError> {
    let failed = |message: String| opencode_api_types::SessionStructuredError {
        r#type: "compaction.failed".to_owned(),
        message,
        status: None,
        response: None,
        retry_after_ms: None,
    };
    let _filled = |text: &str| summary_filled(text);
    let chrono: Vec<&SessionMessageInfo> = messages_newest_first.iter().rev().collect();
    let model_ref = messages_newest_first
        .iter()
        .rev()
        .find_map(|m| match m {
            SessionMessageInfo::Assistant(a) => Some(a.model.clone()),
            _ => None,
        })
        .unwrap_or(ModelRef {
            provider_id: opencode_api_types::ProviderID::from("unknown"),
            id: String::new(),
            variant: None,
        });
    let prompt = {
        let previous = previous_compaction(messages_newest_first);
        let legacy = previous.is_some_and(|c| c.summary.contains(LEGACY_HEADING));
        build_compaction_prompt(previous.is_some(), legacy, chrono.first().is_some_and(|_| false))
    };
    let overhead = (token_estimate(&prompt) + token_estimate(COMPACTION_NUDGE)) as f64;
    // A hook-free preview has no prepared-hook request; the measured size is
    // the estimate the loop already uses.
    let measured_total = estimate_prompt_total(messages_newest_first, &model_ref);
    let unchanged_est = measured_total + overhead;
    let mut fit = if trigger == "overflow" {
        budget - overhead
    } else {
        budget.max(summary_room_tokens(messages_newest_first, trigger)) - overhead
    };
    let mut target = budget - overhead;
    let mut rejections = 0usize;
    let mut rejected: Option<f64> = None;
    let mut as_text = trigger == "overflow";
    let mut retry_policy = RetryPolicy::new();
    loop {
        // The unchanged request is the full history TS `prepare` built.
        let without_tail_messages: Vec<Message> = {
            let keep = chrono.iter().position(|m| {
                Some(m.id()) == split_keep_id(messages_newest_first, &serde_json::Value::Null).as_deref()
            });
            let end = keep.unwrap_or(chrono.len());
            let prefix: Vec<SessionMessageInfo> = chrono[..end].iter().map(|m| (*m).clone()).collect();
            let mut newest: Vec<SessionMessageInfo> = prefix;
            newest.reverse();
            let modalities = model_input_modalities(&model_ref, &serde_json::Value::Null);
            history(&newest, &modalities)
        };
        let history_est = estimate_request_tokens(&without_tail_messages, &prepared.system_text, 0) + overhead;
        let send_messages: Vec<Message> = if as_text {
            match flatten_and_drop_oldest(&prepared.messages, messages_newest_first, &model_ref, target) {
                Some(messages) => messages,
                None => {
                    return Err(failed(
                        "The compaction request cannot be reduced further without losing the latest exchange or checkpoint"
                            .to_owned(),
                    ));
                }
            }
        } else if unchanged_est <= fit {
            prepared.messages.clone()
        } else if history_est <= target {
            without_tail_messages.clone()
        } else if let Some(flat) =
            flatten_and_drop_oldest(&prepared.messages, messages_newest_first, &model_ref, target)
        {
            flat
        } else if rejections > 0 {
            return Err(failed(
                "The compaction request cannot be reduced further without losing the latest exchange or checkpoint"
                    .to_owned(),
            ));
        } else {
            without_tail_messages.clone()
        };
        let structured = !as_text && send_messages.len() == prepared.messages.len()
            || (!as_text && send_messages.len() == without_tail_messages.len());
        let mut prompted = send_messages.clone();
        prompted.push(Message::user(prompt.clone()));
        let fold =
            compaction_stream_fold(client, bus, session_id, &prepared.model, &prompted, &prepared.system_text).await;
        if let Some(error) = &fold.failure_error {
            let too_large = error.is_payload_too_large();
            if (too_large || error.is_media_limit()) && structured && !as_text {
                as_text = true;
                continue;
            }
            if too_large || error.is_context_overflow() {
                let Some(step) = SHRINK_STEPS.get(rejections) else {
                    return Err(failed(fold.failure.clone().unwrap_or_default()));
                };
                let base = rejected.get_or_insert_with(|| {
                    if structured {
                        unchanged_est
                    } else {
                        estimate_request_tokens(&send_messages, &prepared.system_text, 0) + overhead
                    }
                });
                if structured {
                    as_text = true;
                }
                target = (*base * step).floor();
                fit = target;
                rejections += 1;
                continue;
            }
            match retry_policy.next(error, error.is_retryable()) {
                Some((_attempt, delay_ms, _retry)) => {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64)).await;
                    continue;
                }
                None => return Err(failed(fold.failure.clone().unwrap_or_default())),
            }
        }
        if let Some(failure) = &fold.failure {
            return Err(failed(failure.clone()));
        }
        let mut text = fold.text;
        if !summary_filled(&text) {
            let mut nudged = prompted.clone();
            nudged.push(Message::user(COMPACTION_NUDGE.to_owned()));
            let nudge_fold =
                compaction_stream_fold(client, bus, session_id, &prepared.model, &nudged, &prepared.system_text).await;
            if let Some(error) = &nudge_fold.failure_error {
                if error.is_context_overflow() || error.is_payload_too_large() || error.is_media_limit() {
                    let Some(step) = SHRINK_STEPS.get(rejections) else {
                        return Err(failed(nudge_fold.failure.clone().unwrap_or_default()));
                    };
                    let base = rejected.get_or_insert(unchanged_est);
                    target = (*base * step).floor();
                    fit = target;
                    rejections += 1;
                    as_text = true;
                    continue;
                }
                return Err(failed(nudge_fold.failure.clone().unwrap_or_default()));
            }
            if nudge_fold.failure.is_none() {
                text = nudge_fold.text;
            }
        }
        if !summary_filled(&text) {
            let msg = if text.trim().is_empty() {
                "Compaction produced no summary".to_owned()
            } else {
                "Compaction summary did not match the required template".to_owned()
            };
            return Err(failed(msg));
        }
        return Ok(text);
    }
}

/// TS `summaryRoom`: the largest summary request that leaves `RESERVE_MIN`
/// of the window for the summary itself. Unknown window → 0 (the ceiling
/// then governs).
fn summary_room_tokens(_messages: &[SessionMessageInfo], _trigger: &str) -> f64 {
    0.0
}

/// TS `SHRINK_STEPS`: after each "too long" rejection, the next attempt
/// aims at this share of the first rejected request's size.
const SHRINK_STEPS: [f64; 4] = [0.85, 0.7, 0.5, 0.35];

/// TS `estimateRequest` (preview subset: no tools on compaction requests,
/// so system + messages by characters/4, media at the fixed estimates).
fn estimate_request_tokens(messages: &[Message], system_text: &[String], tools: usize) -> f64 {
    let _ = tools;
    system_text.iter().map(|part| token_estimate(part) as f64).sum::<f64>()
        + messages.iter().map(estimate_message_tokens).sum::<f64>()
}

/// TS `estimateMedia`: fixed estimates per MIME, audio/video by base64 size.
fn estimate_media_tokens(mime: &str, base64_len: f64) -> f64 {
    let mime = mime.to_lowercase();
    if mime.starts_with("image/") {
        1_500.0
    } else if mime == "application/pdf" {
        2_000.0
    } else if mime.starts_with("video/") {
        (base64_len / 500.0).ceil().max(1_500.0)
    } else if mime.starts_with("audio/") {
        (base64_len / 650.0).ceil()
    } else {
        0.0
    }
}

fn media_base64_len(source: &opencode_ai::MediaSource) -> f64 {
    match source {
        opencode_ai::MediaSource::Bytes { data } => (data.len() * 4 / 3) as f64,
        opencode_ai::MediaSource::Base64 { data } => data.len() as f64,
        opencode_ai::MediaSource::Url { url } => url.len() as f64,
        opencode_ai::MediaSource::Ref { id, .. } => id.len() as f64,
    }
}

fn estimate_message_tokens(message: &Message) -> f64 {
    match message {
        Message::User(user) => user
            .content
            .iter()
            .map(|part| match part {
                UserContentPart::Text(text) => token_estimate(&text.text) as f64,
                UserContentPart::Media(media) => {
                    let mime = media.media.media_type.as_str();
                    let len = media_base64_len(&media.media.source);
                    estimate_media_tokens(mime, len)
                }
            })
            .sum(),
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .map(|part| match part {
                AssistantContentPart::Text(text) => token_estimate(&text.text) as f64,
                AssistantContentPart::Reasoning(reasoning) => token_estimate(&reasoning.text) as f64,
                AssistantContentPart::ToolCall(call) => {
                    token_estimate(&serde_json::to_string(&call.input).unwrap_or_default()) as f64
                        + token_estimate(&call.name) as f64
                }
                _other => 0.0,
            })
            .sum(),
        Message::Tool(tool) => tool
            .content
            .iter()
            .map(|part| match &part.result {
                ToolResultValue::Text { value } => token_estimate(value) as f64,
                ToolResultValue::Json { value } => {
                    token_estimate(&serde_json::to_string(value).unwrap_or_default()) as f64
                }
                ToolResultValue::Error { value } => token_estimate(value) as f64,
                ToolResultValue::Content { value } => value
                    .iter()
                    .map(|item| match item {
                        opencode_ai::ToolResultContentPart::Text { text } => token_estimate(text) as f64,
                        opencode_ai::ToolResultContentPart::File { mime, uri, data, .. } => {
                            let len =
                                uri.as_deref().map(str::len).or_else(|| data.as_deref().map(str::len)).unwrap_or(0)
                                    as f64;
                            estimate_media_tokens(mime, len)
                        }
                    })
                    .sum(),
            })
            .sum(),
        Message::System(_system) => 0.0,
    }
}

/// TS `TRANSCRIPT_LEVELS` + `clip` (2_000 chars from each end).
const TRANSCRIPT_CLIP: usize = 2_000;

fn transcript_clip(value: &str) -> String {
    if value.chars().count() <= TRANSCRIPT_CLIP {
        return value.to_owned();
    }
    let chars: Vec<char> = value.chars().collect();
    let half = TRANSCRIPT_CLIP / 2;
    let omitted = chars.len() - TRANSCRIPT_CLIP;
    let head: String = chars[..half].iter().collect();
    let tail: String = chars[chars.len() - half..].iter().collect();
    format!("{head}\n[… {omitted} characters omitted …]\n{tail}")
}

/// TS `flattenMessage`: one request message as transcript lines at a
/// shortening level (0 whole; 1 tool outputs cut; 2 tool outputs out and
/// tool inputs cut; 3 user text only, cut; 4 omitted).
fn flatten_message(message: &Message, level: usize) -> String {
    if level >= 4 {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    match message {
        Message::System(_) => {}
        Message::User(user) => {
            for part in &user.content {
                match part {
                    UserContentPart::Text(text) => {
                        if text.text.is_empty() {
                            continue;
                        }
                        let body = if level >= 3 { transcript_clip(&text.text) } else { text.text.clone() };
                        lines.push(format!("[User]: {body}"));
                    }
                    UserContentPart::Media(_) => {
                        if level < 3 {
                            lines.push("[media omitted]".to_owned());
                        }
                    }
                }
            }
        }
        Message::Assistant(assistant) => {
            if level >= 3 {
                return String::new();
            }
            for part in &assistant.content {
                match part {
                    AssistantContentPart::Text(text) => {
                        if !text.text.is_empty() {
                            lines.push(format!("[Assistant]: {}", text.text));
                        }
                    }
                    AssistantContentPart::ToolCall(call) => {
                        let input = serde_json::to_string(&call.input).unwrap_or_default();
                        let shown = if level >= 2 { transcript_clip(&input) } else { input };
                        lines.push(format!("[Assistant tool call]: {}({shown})", call.name));
                    }
                    AssistantContentPart::Reasoning(_) => {}
                    _other => {}
                }
            }
        }
        Message::Tool(tool) => {
            if level >= 3 {
                return String::new();
            }
            for part in &tool.content {
                let (label, output) = match &part.result {
                    ToolResultValue::Error { value } => ("Tool error", value.clone()),
                    ToolResultValue::Text { value } => ("Tool result", value.clone()),
                    ToolResultValue::Json { value } => {
                        ("Tool result", serde_json::to_string(value).unwrap_or_default())
                    }
                    ToolResultValue::Content { value } => (
                        "Tool result",
                        value
                            .iter()
                            .map(|item| match item {
                                opencode_ai::ToolResultContentPart::Text { text } => text.clone(),
                                opencode_ai::ToolResultContentPart::File { mime, filename, uri, .. } => {
                                    match filename {
                                        Some(name) => format!("[Attached {mime}: {name}]"),
                                        None => match uri {
                                            Some(uri) => format!("[Attached {mime}: {uri}]"),
                                            None => format!("[Attached {mime}]"),
                                        },
                                    }
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                };
                if level >= 2 {
                    lines.push(format!("[{label} omitted]"));
                } else {
                    let shown = if level >= 1 { transcript_clip(&output) } else { output };
                    lines.push(format!("[{label}]: {shown}"));
                }
            }
        }
    }
    lines.join("\n")
}

/// TS `flattenAndDropOldest`: history that has to change goes out as
/// `[previous compaction][transcript]` — the previous summary (already
/// shortened kept text beside it) plus the conversation since as one text
/// message, shortened oldest-first level by level until `target` fits.
/// `None` when it cannot fit even so.
fn flatten_and_drop_oldest(
    request_messages: &[Message],
    messages_newest_first: &[SessionMessageInfo],
    model_ref: &ModelRef,
    target: f64,
) -> Option<Vec<Message>> {
    let previous = previous_compaction(messages_newest_first);
    let chronological = runner_window(messages_newest_first);
    // `end`: just past the previous compaction's LLM message (the checkpoint
    // is the first lowered message when present).
    let end = if previous.is_some() { 1 } else { 0 };
    let lead: Vec<Message> = match previous {
        Some(completed) => vec![checkpoint_message(completed, "")],
        None => request_messages[..end.min(request_messages.len())].to_vec(),
    };
    let recent = previous.map(compaction_kept).unwrap_or_default();
    let mut exchanges: Vec<[String; 5]> = Vec::new();
    if !recent.is_empty() {
        exchanges.push([recent.clone(), recent.clone(), recent.clone(), recent.clone(), String::new()]);
    }
    let mut groups: Vec<Vec<Message>> = Vec::new();
    for message in request_messages.iter().skip(end) {
        let starts = matches!(message, Message::User(_)) || groups.is_empty();
        if starts {
            groups.push(vec![message.clone()]);
        } else {
            groups.last_mut().expect("group exists").push(message.clone());
        }
    }
    for group in &groups {
        let renders: [String; 5] = [0, 1, 2, 3, 4].map(|level| {
            group
                .iter()
                .map(|message| flatten_message(message, level))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        });
        if !renders[0].is_empty() {
            exchanges.push(renders);
        }
    }
    if exchanges.is_empty() {
        return None;
    }
    let note = |omitted: usize| {
        if omitted == 0 {
            String::new()
        } else if omitted == 1 {
            "[1 older exchange omitted]\n\n".to_owned()
        } else {
            format!("[{omitted} older exchanges omitted]\n\n")
        }
    };
    let size = |text: &str| if text.is_empty() { 0 } else { token_estimate(text) + 1 };
    let lead_est = estimate_request_tokens(&lead, &[], 0);
    let room = target - lead_est - token_estimate(&note(exchanges.len())) as f64;
    let mut levels = vec![0usize; exchanges.len()];
    let mut total: i64 = exchanges.iter().map(|renders| size(&renders[0])).sum();
    let newest = exchanges.len() - 1;
    for level in [1usize, 2, 3, 4] {
        for index in 0..exchanges.len() {
            if total as f64 <= room {
                break;
            }
            // The newest exchange is shortened but never left out.
            if index == newest && exchanges[index][level].is_empty() {
                continue;
            }
            total += size(&exchanges[index][level]) - size(&exchanges[index][levels[index]]);
            levels[index] = level;
        }
    }
    if total as f64 > room {
        return None;
    }
    let omitted = levels.iter().enumerate().filter(|(index, level)| exchanges[*index][**level].is_empty()).count();
    let text = exchanges
        .iter()
        .enumerate()
        .map(|(index, renders)| renders[levels[index]].clone())
        .filter(|render| !render.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let _ = model_ref;
    let _ = chronological;
    let mut out = lead;
    out.push(Message::user(format!("{}{text}", note(omitted))));
    Some(out)
}

/// Compact one session synchronously (manual or automatic, non-native):
/// summarize the durable history, persist the completed checkpoint
/// (replacing the running row, or opening one for `auto`), and publish
/// started/ended/failed. Failure kinds mirror TS:
/// `compaction.unavailable` (nothing to compact / no model),
/// `compaction.failed` (template/empty summary or stream error).
async fn run_manual_compaction(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    input_id: Option<&str>,
    bus: &EventBus,
) -> Result<(), String> {
    compact_session(store, client, config, session_id, reason, input_id, bus, "auto").await
}

/// `run_manual_compaction` with an explicit overflow trigger (TS
/// `compact({reason:"overflow"})`): the estimate already ran low, so the
/// first attempt aims below it and the history only goes out as text.
#[allow(clippy::too_many_arguments)]
async fn compact_session(
    store: &Store,
    client: &Client,
    config: &serde_json::Value,
    session_id: &str,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    input_id: Option<&str>,
    bus: &EventBus,
    trigger_override: &str,
) -> Result<(), String> {
    super::event_bus::publish_compaction_started_reason(bus, session_id, input_id, reason.clone());
    let fail_with = |error: opencode_api_types::SessionStructuredError| {
        let message = error.message.clone();
        (error, message)
    };
    let Some(session) = store.get(session_id).await.ok().flatten() else {
        let error = opencode_api_types::SessionStructuredError {
            r#type: "compaction.unavailable".to_owned(),
            message: format!("Session not found: {session_id}"),
            status: None,
            response: None,
            retry_after_ms: None,
        };
        let (error, message) = fail_with(error);
        super::event_bus::publish_compaction_failed_reason(bus, session_id, input_id, error.clone(), reason.clone());
        if let Some(input_id) = input_id {
            let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
        }
        return Err(message);
    };
    let Some(model_ref) = session.model.clone() else {
        let error = opencode_api_types::SessionStructuredError {
            r#type: "compaction.unavailable".to_owned(),
            message: format!("Session {session_id} has no model configured"),
            status: None,
            response: None,
            retry_after_ms: None,
        };
        let (error, message) = fail_with(error);
        super::event_bus::publish_compaction_failed_reason(bus, session_id, input_id, error.clone(), reason.clone());
        if let Some(input_id) = input_id {
            let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
        }
        return Err(message);
    };
    let messages = match store.messages(session_id).await {
        Ok(Some(m)) => m,
        _ => {
            let error = opencode_api_types::SessionStructuredError {
                r#type: "compaction.unavailable".to_owned(),
                message: format!("Session not found: {session_id}"),
                status: None,
                response: None,
                retry_after_ms: None,
            };
            let (error, message) = fail_with(error);
            super::event_bus::publish_compaction_failed_reason(
                bus,
                session_id,
                input_id,
                error.clone(),
                reason.clone(),
            );
            if let Some(input_id) = input_id {
                let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
            }
            return Err(message);
        }
    };
    // An automatic compaction swaps in a held background summary when one
    // fits; everything else summarizes fresh.
    if input_id.is_none() {
        if let Some(summary) = take_precomputed_summary(store, session_id, &messages, config).await {
            return persist_compaction_summary(
                store,
                bus,
                session_id,
                None,
                reason,
                model_ref,
                summary.text,
                Some(summary.keep_id),
            )
            .await;
        }
    }
    // Native (provider) compaction: when the model declares it, the
    // provider returns the replacement window and there is no textual
    // summary. Manual delivery still opens the running row first.
    if model_is_native_compaction(store, config, session_id, &model_ref).await {
        let budget_tokens = {
            let root = session_root_directory(store, session_id).await.unwrap_or_default();
            match super::catalogs::all_models_for(&root, store).await {
                Ok(models) => models
                    .iter()
                    .find(|m| m.provider_id == model_ref.provider_id && m.id == model_ref.id)
                    .map(|info| compaction_ceiling(&info.limit, config.pointer("/compaction/buffer")))
                    .unwrap_or(f64::INFINITY),
                Err(_) => f64::INFINITY,
            }
        };
        return match compact_natively(client, store, config, session_id, &messages, &model_ref, budget_tokens).await {
            Ok((window, tokens)) => {
                persist_compaction_native_summary(store, bus, session_id, input_id, reason, model_ref, window, tokens)
                    .await
            }
            Err(error) => {
                let (error, message) = fail_with(error);
                super::event_bus::publish_compaction_failed_reason(
                    bus,
                    session_id,
                    input_id,
                    error.clone(),
                    reason.clone(),
                );
                if let Some(input_id) = input_id {
                    let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
                }
                Err(message)
            }
        };
    }
    let keep_id = split_keep_id(&messages, config);
    let prepared = match prepare_compaction_request(store, config, session_id, &messages, &model_ref).await {
        Ok(prepared) => prepared,
        Err(error) => {
            let (error, message) = fail_with(error);
            super::event_bus::publish_compaction_failed_reason(
                bus,
                session_id,
                input_id,
                error.clone(),
                reason.clone(),
            );
            if let Some(input_id) = input_id {
                let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
            }
            return Err(message);
        }
    };
    let trigger_name = if input_id.is_some() {
        "manual"
    } else if trigger_override == "overflow" {
        "overflow"
    } else if reason == opencode_api_types::SessionMessageCompactionRunningReason::Auto {
        "auto"
    } else {
        "overflow"
    };
    let budget_tokens = {
        let root = session_root_directory(store, session_id).await.unwrap_or_default();
        match super::catalogs::all_models_for(&root, store).await {
            Ok(models) => models
                .iter()
                .find(|m| m.provider_id == model_ref.provider_id && m.id == model_ref.id)
                .map(|info| compaction_ceiling(&info.limit, config.pointer("/compaction/buffer")))
                .unwrap_or(f64::INFINITY),
            Err(_) => f64::INFINITY,
        }
    };
    let text = match summarize_with_prepared(client, bus, session_id, prepared, trigger_name, budget_tokens, &messages)
        .await
    {
        Ok(text) => text,
        Err(error) => {
            let (error, message) = fail_with(error);
            super::event_bus::publish_compaction_failed_reason(
                bus,
                session_id,
                input_id,
                error.clone(),
                reason.clone(),
            );
            if let Some(input_id) = input_id {
                let _ = store.replace_compaction_failed(session_id, input_id, reason, &error).await;
            }
            return Err(message);
        }
    };
    persist_compaction_summary(store, bus, session_id, input_id, reason, model_ref, text, keep_id).await
}

/// TS `model.compaction?.type === "native"`: the cataloged model (or the
/// provider/variant settings folded into it) declares native compaction.
async fn model_is_native_compaction(
    store: &Store,
    config: &serde_json::Value,
    session_id: &str,
    model_ref: &ModelRef,
) -> bool {
    // A settings override in the raw config can declare it directly.
    let declared = |value: &serde_json::Value| -> bool {
        value.get("compaction").and_then(|c| c.get("type")).and_then(|t| t.as_str()) == Some("native")
    };
    if let Some(provider) = config.pointer("/providers").and_then(|p| p.get(model_ref.provider_id.as_str())) {
        if declared(provider) {
            return true;
        }
        if let Some(models) = provider.get("models").and_then(|m| m.get(model_ref.id.as_str())) {
            if declared(models) {
                return true;
            }
            if let Some(variant) = &model_ref.variant
                && let Some(v) = models.get("variants").and_then(|vs| vs.get(variant.as_str()))
                && declared(v)
            {
                return true;
            }
        }
    }
    let root = session_root_directory(store, session_id).await.unwrap_or_default();
    let _ = root;
    match super::catalogs::all_models_for(&root, store).await {
        Ok(models) => models.iter().any(|info| {
            info.provider_id == model_ref.provider_id
                && info.id == model_ref.id
                && info.settings.as_ref().is_some_and(|settings| {
                    matches!(settings.compaction, Some(opencode_api_types::ProviderCompaction::Native(_)))
                })
        }),
        Err(_) => false,
    }
}

/// TS `recentUserMessages`: the newest whole, real user messages within
/// `keep` tokens (skills stripped), as lowered LLM messages.
fn recent_user_messages(
    messages_newest_first: &[SessionMessageInfo],
    config: &serde_json::Value,
    model_ref: &ModelRef,
) -> Vec<Message> {
    let keep = compaction_keep_tokens(config);
    let mut chrono: Vec<SessionMessageInfo> = messages_newest_first.iter().rev().cloned().collect();
    for message in &mut chrono {
        if let SessionMessageInfo::User(user) = message {
            user.skills = None;
        }
    }
    let users: Vec<SessionMessageInfo> =
        chrono.into_iter().filter(|m| matches!(m, SessionMessageInfo::User(_))).collect();
    let mut reversed = users;
    reversed.reverse();
    let modalities = model_input_modalities(model_ref, config);
    let sendable = history(&reversed, &modalities);
    let mut total: i64 = 0;
    let mut start = sendable.len();
    while start > 0 {
        let size = estimate_message_tokens(&sendable[start - 1]) as i64 + 1;
        if total + size > keep {
            break;
        }
        total += size;
        start -= 1;
    }
    sendable[start..].to_vec()
}

/// TS `compactNatively` + `deliver` (non-hook path): trigger first when
/// the model's API supports it (retained recent users + checkpoint),
/// else the explicit endpoint replacement window, else the typed
/// unsupported-operation failure. A "too long" rejection shrinks to
/// text like `summarize`; a payload/media rejection on a structured
/// request resends as text, once.
async fn compact_natively(
    client: &Client,
    store: &Store,
    config: &serde_json::Value,
    session_id: &str,
    messages_newest_first: &[SessionMessageInfo],
    model_ref: &ModelRef,
    budget: f64,
) -> Result<(Vec<Message>, Option<TokenUsageInfo>), opencode_api_types::SessionStructuredError> {
    let failed = |message: String| opencode_api_types::SessionStructuredError {
        r#type: "compaction.failed".to_owned(),
        message,
        status: None,
        response: None,
        retry_after_ms: None,
    };
    let unsupported = |message: String| opencode_api_types::SessionStructuredError {
        r#type: "provider.unsupported-operation".to_owned(),
        message,
        status: None,
        response: None,
        retry_after_ms: None,
    };
    let has_text = messages_newest_first.iter().any(|m| !message_to_text(m).is_empty());
    if !has_text {
        return Err(opencode_api_types::SessionStructuredError {
            r#type: "compaction.unavailable".to_owned(),
            message: "Nothing to compact yet".to_owned(),
            status: None,
            response: None,
            retry_after_ms: None,
        });
    }
    let root = session_root_directory(store, session_id).await.unwrap_or_default();
    let model = build_model_for(&root, model_ref, config).await.map_err(|e| failed(e.to_string()))?;
    let modalities = model_input_modalities(model_ref, config);
    let chrono_messages = history(messages_newest_first, &modalities);
    let session = store.get(session_id).await.ok().flatten();
    let permissions = session.as_ref().and_then(|s| s.permissions.as_ref());
    let system = select_system(
        &root,
        store,
        session_id,
        "compaction",
        model_ref,
        &[],
        &ruleset_for(config, "compaction", permissions),
    )
    .await;
    let system_text: Vec<String> = system.iter().map(|slice| slice.1.clone()).collect();
    let provider_name = model.provider().as_str().to_owned();
    let api_name = model.api().name().to_owned();
    let can_trigger = model.can_compact(opencode_ai::CompactionMechanism::Trigger);
    let can_endpoint = model.can_compact(opencode_ai::CompactionMechanism::Endpoint);
    if !can_trigger && !can_endpoint {
        return Err(unsupported(format!("Native compaction is not supported for {provider_name}/{api_name}")));
    }
    let mut target = budget;
    let mut rejections = 0usize;
    let mut rejected: Option<f64> = None;
    let mut as_text = false;
    let mut retry_policy = RetryPolicy::new();
    loop {
        let request_messages: Vec<Message> = if as_text {
            match flatten_and_drop_oldest(&chrono_messages, messages_newest_first, model_ref, target) {
                Some(messages) => messages,
                None => {
                    return Err(failed(
                        "The compaction request cannot be reduced further without losing the latest exchange or checkpoint"
                            .to_owned(),
                    ));
                }
            }
        } else {
            chrono_messages.clone()
        };
        let request = Request::messages(model.clone(), request_messages.clone()).system(system_text.join("\n\n"));
        let outcome: Result<Vec<Message>, opencode_ai::AiError> = if can_trigger {
            match client.compact_checkpoint(request).await {
                Ok(resp) => {
                    let retained = recent_user_messages(messages_newest_first, config, model_ref);
                    let checkpoint = Message::assistant_parts([AssistantContentPart::Compaction(resp.checkpoint)]);
                    let mut window = retained;
                    window.push(checkpoint);
                    Ok(window)
                }
                Err(error) => Err(error),
            }
        } else {
            match client.compact(request).await {
                Ok(resp) => Ok(resp.replacement),
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(window) => {
                let tokens = None;
                return Ok((window, tokens));
            }
            Err(error) => {
                let too_large = error.is_payload_too_large();
                if (too_large || error.is_media_limit()) && !as_text {
                    as_text = true;
                    continue;
                }
                if too_large || error.is_context_overflow() {
                    let Some(step) = SHRINK_STEPS.get(rejections) else {
                        return Err(failed(error.to_string()));
                    };
                    let base =
                        *rejected.get_or_insert_with(|| estimate_request_tokens(&request_messages, &system_text, 0));
                    as_text = true;
                    target = (base * step).floor();
                    rejections += 1;
                    continue;
                }
                match retry_policy.next(&error, error.is_retryable()) {
                    Some((_attempt, delay_ms, _retry)) => {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64)).await;
                        continue;
                    }
                    None => return Err(unsupported(error.to_string())),
                }
            }
        }
    }
}

/// Persist a native window: completed checkpoint with
/// `native.messages` and an empty summary text (TS `publish` with
/// `native`), publishing `session.compaction.ended` carrying it.
#[allow(clippy::too_many_arguments)]
async fn persist_compaction_native_summary(
    store: &Store,
    bus: &EventBus,
    session_id: &str,
    input_id: Option<&str>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    model_ref: ModelRef,
    window: Vec<Message>,
    tokens: Option<TokenUsageInfo>,
) -> Result<(), String> {
    let owned_input_id: String = match input_id {
        Some(id) => id.to_owned(),
        None => {
            let id = format!("msg_{}", opencode_api::id::ascending());
            let running = SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Running(
                opencode_api_types::SessionMessageCompactionRunning {
                    r#type: Default::default(),
                    id: id.clone().into(),
                    metadata: None,
                    time: opencode_api_types::SessionInboxUserTime { created: now_ms() as f64 },
                    status: Default::default(),
                    reason: reason.clone(),
                    summary: String::new(),
                },
            ));
            store.append_message(session_id, running).await.map_err(|e| e.to_string())?;
            id
        }
    };
    let native: opencode_api_types::SessionMessageNative = {
        let mut map = indexmap::IndexMap::new();
        let messages = serde_json::to_value(&window).map_err(|e| e.to_string())?;
        map.insert("messages".to_owned(), messages);
        map
    };
    store
        .replace_compaction_completed_native(
            session_id,
            &owned_input_id,
            reason.clone(),
            "",
            &model_ref,
            tokens.clone(),
            None,
            Some(native.clone()),
        )
        .await
        .map_err(|e| e.to_string())?;
    super::event_bus::publish_compaction_ended_reason_native(
        bus,
        session_id,
        "",
        Some(model_ref.clone()),
        tokens,
        reason,
        None,
        Some(native),
    );
    Ok(())
}

/// A swapped-in background summary (TS `usePrecomputed`).
struct SwappedSummary {
    text: String,
    keep_id: String,
}

/// Take the session's held background summary when it still describes this
/// conversation and its tail is short, waiting for one still being written.
/// `None` (after dropping the held entry) when it cannot be used; the
/// caller then summarizes as usual. A manual compaction never swaps.
async fn take_precomputed_summary(
    _store: &Store,
    session_id: &str,
    messages_newest_first: &[SessionMessageInfo],
    config: &serde_json::Value,
) -> Option<SwappedSummary> {
    let held = precomputed_registry().lock().unwrap_or_else(|p| p.into_inner()).remove(session_id)?;
    let window = runner_window(messages_newest_first);
    let budget = config.pointer("/compaction/keep").and_then(|v| v.as_f64()).unwrap_or(15_000.0);
    let _ = budget;
    let index = held_index(&held, &window)?;
    if tail_tokens(&window, index) > held.tail_limit {
        held.handle.abort();
        return None;
    }
    match held.handle.await {
        Ok(Ok(text)) => Some(SwappedSummary { text, keep_id: held.keep_id }),
        _ => None,
    }
}

/// TS `SessionCompaction.precompute`: once the context nears the ceiling,
/// summarize everything before the latest response in the background and
/// hold it until automatic compaction is due. Never waits for the summary.
#[allow(clippy::too_many_arguments)]
pub(super) async fn precompute_compaction(
    store: &Store,
    client: &Client,
    bus: &EventBus,
    config: &serde_json::Value,
    session_id: &str,
    messages_newest_first: &[SessionMessageInfo],
    model_ref: &ModelRef,
    ceiling: f64,
) {
    // Settings gate (TS: `background` and `auto` both on).
    let background = config.pointer("/compaction/background").and_then(|v| v.as_bool()).unwrap_or(true);
    let auto = config.pointer("/compaction/auto").and_then(|v| v.as_bool()).unwrap_or(true);
    if !background || !auto {
        return;
    }
    // TS `precompute` never runs for a native-compaction model: there is
    // no textual summary to hold in the background.
    if model_is_native_compaction(store, config, session_id, model_ref).await {
        return;
    }
    let window = runner_window(messages_newest_first);
    if window.is_empty() {
        return;
    }
    let estimate = estimate_prompt_total(messages_newest_first, model_ref);
    let first_measured = window.iter().position(|m| has_measured_prompt(m, model_ref));
    let cycle_start = first_measured
        .and_then(|idx| match window[idx] {
            SessionMessageInfo::Assistant(assistant) => assistant.tokens.as_ref(),
            _ => None,
        })
        .map(prompt_tokens)
        .unwrap_or(0.0);
    let lead = PRECOMPUTE_LEAD.min((ceiling - cycle_start) / 2.0);
    if estimate < ceiling - lead {
        return;
    }
    let Some(anchor_index) = window.iter().rposition(|m| has_measured_prompt(m, model_ref)) else {
        return;
    };
    if anchor_index == 0 {
        return;
    }
    let anchor = window[anchor_index];
    let anchor_id = anchor.id().to_owned();
    let anchor_time = anchor.time_created() as i64;
    // After a model switch nothing is cached for the new model yet.
    if let SessionMessageInfo::Assistant(assistant) = anchor {
        if assistant.model.id != model_ref.id {
            return;
        }
        let variant_mismatch = match (&assistant.model.variant, &model_ref.variant) {
            (Some(a), Some(b)) => a != b,
            (None, None) => false,
            _ => true,
        };
        if variant_mismatch {
            return;
        }
    }
    // The latest response must still be inside its prompt-cache lifetime.
    let ttl = config
        .pointer("/providers")
        .and_then(|p| p.get(model_ref.provider_id.as_str()))
        .and_then(|provider| provider.get("models"))
        .and_then(|models| models.get(model_ref.id.as_str()))
        .and_then(|model| model.get("cache"))
        .and_then(|cache| cache.get("ttl"))
        .and_then(|ttl| ttl.as_str());
    if now_ms() - anchor_time > cache_lifetime_ms(ttl) - CACHE_MARGIN_MS {
        return;
    }

    let session_key = session_id.to_owned();
    let failures = {
        let mut registry = precomputed_registry().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = registry.get(&session_key) {
            let failed = existing.handle.is_finished();
            let existing_failures = existing.failures + if failed { 1 } else { 0 };
            match held_index(existing, &window) {
                Some(index) if !failed && tail_tokens(&window, index) <= existing.tail_limit => return,
                Some(_) if existing.keep_id == anchor_id || existing_failures >= PRECOMPUTE_MAX_FAILURES => return,
                _ => {}
            }
            let taken = registry.remove(&session_key);
            if let Some(old) = taken {
                old.handle.abort();
            }
            existing_failures
        } else {
            0
        }
    };

    let prefix: Vec<SessionMessageInfo> = window[..anchor_index].iter().map(|m| (*m).clone()).collect();
    let prompt_messages_newest: Vec<SessionMessageInfo> = prefix.iter().rev().cloned().collect();
    let prepared = match prepare_compaction_request(store, config, session_id, &prompt_messages_newest, model_ref).await
    {
        Ok(prepared) => prepared,
        Err(_) => return,
    };
    let client_background = client.clone();
    let bus_background = bus.clone();
    let session_background = session_id.to_owned();
    let prefix_background = prompt_messages_newest.clone();
    let handle = tokio::spawn(async move {
        match summarize_with_prepared(
            &client_background,
            &bus_background,
            &session_background,
            prepared,
            "auto",
            ceiling,
            &prefix_background,
        )
        .await
        {
            Ok(text) => Ok(text),
            Err(error) => Err(error.message),
        }
    });
    let first_id = window.first().map(|m| m.id().to_owned());
    precomputed_registry().lock().unwrap_or_else(|p| p.into_inner()).insert(
        session_key,
        PrecomputedSummary { first_id, keep_id: anchor_id, tail_limit: tail_limit(ceiling), failures, handle },
    );
}

/// TS `SessionCompaction` publish step for a finished summary: persist the
/// completed checkpoint (replacing the running row, or opening one for an
/// automatic compaction) and publish `session.compaction.ended` carrying
/// `metadata.keepID`. Summary failures never reach here.
async fn persist_compaction_summary(
    store: &Store,
    bus: &EventBus,
    session_id: &str,
    input_id: Option<&str>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    model_ref: opencode_api_types::ModelRef,
    text: String,
    keep_id: Option<String>,
) -> Result<(), String> {
    let owned_input_id: String = match input_id {
        Some(id) => id.to_owned(),
        None => {
            let id = format!("msg_{}", opencode_api::id::ascending());
            let running = SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Running(
                opencode_api_types::SessionMessageCompactionRunning {
                    r#type: Default::default(),
                    id: id.clone().into(),
                    metadata: None,
                    time: opencode_api_types::SessionInboxUserTime { created: now_ms() as f64 },
                    status: Default::default(),
                    reason: reason.clone(),
                    summary: String::new(),
                },
            ));
            store.append_message(session_id, running).await.map_err(|e| e.to_string())?;
            id
        }
    };
    store
        .replace_compaction_completed(
            session_id,
            &owned_input_id,
            reason.clone(),
            &text,
            &model_ref,
            None,
            keep_id.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;
    super::event_bus::publish_compaction_ended_reason_keep(
        bus,
        session_id,
        &text,
        Some(model_ref.clone()),
        None,
        reason,
        keep_id.as_deref(),
    );
    Ok(())
}

const SUMMARY_TEMPLATE: &str = "You MUST use this format for your response (you may omit sections that aren't applicable). Do not include the <template> tags in your response.\n<template>\n## Objective\n- [one or two brief sentences describing what the user is trying to accomplish]\n\n## Requirements\n- [constraints, preferences, requirements, and scope boundaries stated by the user, or \"(none)\"]\n\n## Decisions\n- [decisions already made and why, or \"(none)\"]\n\n## Work State\nBreak the objective into smaller goals and report which are completed, which are being worked on, and which are blocked.\n### Completed\n- [goals that have been completed; otherwise \"(none)\"]\n\n### Active\n- [goals currently being worked on; otherwise \"(none)\"]\n\n### Blocked\n- [anything blocking progress, and why; otherwise \"(none)\"]\n\n## Next Move\n1. [ordered list of next actions, or \"(none)\"]\n\n## Relevant Files\nList the files and directories, other than the current working directory, that another agent would need to open to continue this work. Include at most 15, most important first. Do not list every file that was read or changed. Include paths outside the current working directory when relevant. If none, write \"(none)\".\n- `[file or directory path]`: [brief reason it matters]\n\n## Important Context\n- [facts the next agent cannot continue without and cannot easily find on its own; or \"(none)\"]\n</template>";

const SUMMARY_RULES: &str = "Rules:\n- Keep each section concise. Use terse, single-line bullets, not prose paragraphs or nested lists.\n- Prefer short references over detailed restatement. It is fine to leave out information the next agent can recover from the code or the files listed above.\n- Preserve exact file paths, symbols, commands, error strings, URLs, and identifiers.\n- Carry forward only user questions or requests that remain unanswered or require further action. Do not repeat ones that newer history has answered or resolved. Preserve exact wording when carrying one forward.\n- Preserve consequential workflow state, including whether changes are uncommitted, committed, pushed, under review, or merged.\n- Do not mention the summary process or that context was compacted.";

const COMPACTION_NUDGE: &str = "The previous response did not fill in the required summary template. Do not call tools. Return the summary as text using the exact section headings from the template.";

/// TS `CodeModeRepl.EMPTY_NOTICE`.
const REPL_EMPTY_NOTICE: &str = "The Code Mode REPL is empty: variables, functions, and classes from earlier execute calls do not exist here (even if a compaction summary lists them). Redefine what you need before using it, and check before repeating side-effecting actions.";

const LEGACY_HEADING: &str = "## Additional Context";

/// TS `SessionCompaction.buildPrompt` (`jobs` is the preview's
/// `compaction_jobs` flag value; previous/legacy drive the update form).
fn build_compaction_prompt(update: bool, legacy: bool, jobs: bool) -> String {
    let shared = [
        format!(
            "Summarize only what the user and the assistant said and did. Leave out instructions and setup the assistant was given rather than told by the user: repository conventions, instruction files such as AGENTS.md, and environment details like {}. The next agent receives current versions of all of these separately.",
            if jobs { "this session's ID" } else { "the session ID" }
        ),
        SUMMARY_TEMPLATE.to_owned(),
        SUMMARY_RULES.to_owned(),
        "Do not continue the task or call tools.".to_owned(),
        "Return only the structured summary in the requested format. Do not include a preamble, explanation, or other commentary.".to_owned(),
    ];
    if !update {
        let mut parts = vec!["You MUST summarize the conversation above into a structured summary that will be given to another agent to resume the work.".to_owned()];
        parts.extend(shared);
        return parts.join("\n\n");
    }
    let mut parts =
        vec!["Update the existing checkpoint in the conversation above into one consolidated summary.".to_owned()];
    if legacy {
        parts.push("The existing checkpoint was written with an earlier format that recorded far more detail than this one asks for. Rewrite it at the level of detail described below rather than carrying its detail forward. Keep its requirements, decisions, and open questions; they came from earlier conversation with the user.".to_owned());
    }
    parts.push("Newer history always takes precedence over the existing checkpoint. Preserve previous information unless newer history clearly contradicts, supersedes, resolves, or makes it stale. If something is no longer relevant to continuing the work, you may remove it.".to_owned());
    parts.push("Incorporate newer requirements, decisions, progress, and context. Reconcile Work State and Next Move: move completed work out of Active, remove resolved blockers and answered questions, and preserve unresolved or pending work.".to_owned());
    parts.push(format!(
        "Return only the updated Markdown sections. Do not reproduce the {} wrapper tags from the previous checkpoint.",
        if jobs {
            "`<conversation-checkpoint>`, `<summary>`, `<recent-context>`, `<subagents>`, or `<background-work>`"
        } else {
            "`<conversation-checkpoint>`, `<summary>`, or `<recent-context>`"
        }
    ));
    parts.extend(shared);
    parts.join("\n\n")
}

/// TS `previousCompaction`: the first loaded message when it is a completed compaction.
fn previous_compaction(messages_newest_first: &[SessionMessageInfo]) -> Option<&SessionMessageCompactionCompleted> {
    let chronological = runner_window(messages_newest_first);
    match chronological.first() {
        Some(SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(completed))) => Some(completed),
        _ => None,
    }
}

/// TS `filled`: a summary reply contains at least one template heading line.
fn summary_filled(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim();
        SUMMARY_TEMPLATE.lines().any(|heading| heading.starts_with("##") && heading == trimmed)
    })
}

fn compaction_jobs_enabled(config: &serde_json::Value) -> bool {
    config.pointer("/experimental/compaction_jobs").and_then(|value| value.as_bool()).unwrap_or(false)
}

fn compaction_keep_tokens(config: &serde_json::Value) -> i64 {
    config.pointer("/compaction/keep").and_then(|value| value.as_i64()).unwrap_or(15_000)
}

/// TS `Token.estimate`: `round(len / 4)` over UTF-16 code units (JS string length).
fn token_estimate(text: &str) -> i64 {
    (text.encode_utf16().count() as f64 / 4.0).round() as i64
}

/// TS `splitConversation` + `recentStart` + `oldestToDrop`: the id of the
/// first message kept verbatim beside the new summary.
fn split_keep_id(messages_newest_first: &[SessionMessageInfo], config: &serde_json::Value) -> Option<String> {
    let keep = compaction_keep_tokens(config);
    let chronological: Vec<&SessionMessageInfo> = messages_newest_first.iter().rev().collect();
    let entries: Vec<(&SessionMessageInfo, String)> = chronological
        .iter()
        .copied()
        .filter_map(|message| {
            let text = message_to_text(message);
            (!text.is_empty()).then_some((message, text))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    // TS `oldestToDrop` with size = Token.estimate(text) + 1.
    let mut total: i64 = 0;
    let mut start = entries.len();
    while start > 0 {
        let next = total + token_estimate(&entries[start - 1].1) + 1;
        if next > keep {
            break;
        }
        total = next;
        start -= 1;
    }
    let index = if start > 0 {
        start
    } else {
        // Everything fits: keep only the latest exchange.
        let latest_user = entries.iter().rposition(|(message, _)| matches!(message, SessionMessageInfo::User(_)));
        match latest_user {
            Some(index) if index > 0 => index,
            _ => {
                let previous = previous_compaction(messages_newest_first);
                let kept_text = previous.map(compaction_kept).unwrap_or_default();
                if previous.is_some() && !kept_text.is_empty() { 0 } else { entries.len() }
            }
        }
    };
    entries.get(index).map(|(message, _)| message.id().to_owned())
}

fn compaction_prompt_for(messages_newest_first: &[SessionMessageInfo], config: &serde_json::Value) -> String {
    let previous = previous_compaction(messages_newest_first);
    let legacy = previous.is_some_and(|completed| completed.summary.contains(LEGACY_HEADING));
    build_compaction_prompt(previous.is_some(), legacy, compaction_jobs_enabled(config))
}

/// TS `SessionCompaction.promptTokens`: prompt-side measured usage only.
fn prompt_tokens(tokens: &TokenUsageInfo) -> f64 {
    tokens.input + tokens.cache.read + tokens.cache.write
}

/// TS `hasMeasuredPrompt`: assistant, this provider, no error, measured prompt tokens.
fn has_measured_prompt(message: &SessionMessageInfo, model_ref: &ModelRef) -> bool {
    match message {
        SessionMessageInfo::Assistant(a) => {
            a.model.provider_id == model_ref.provider_id
                && a.model.id == model_ref.id
                && a.error.is_none()
                && a.tokens.as_ref().is_some_and(|t| prompt_tokens(t) > 0.0)
        }
        _ => false,
    }
}

/// TS `PRECOMPUTE_LEAD` / `PRECOMPUTED_TAIL_SHARE` / `PRECOMPUTE_MAX_FAILURES`.
const PRECOMPUTE_LEAD: f64 = 60_000.0;
const PRECOMPUTED_TAIL_SHARE: f64 = 0.4;
const PRECOMPUTE_MAX_FAILURES: usize = 2;
const CACHE_LIFETIME_MS: i64 = 5 * 60_000;
const CACHE_MARGIN_MS: i64 = 30_000;

/// A held background summary of everything before `keep_id`, swapped in by
/// the next automatic compaction when its tail is still short
/// (TS `Precomputed` + one held summary per session).
struct PrecomputedSummary {
    first_id: Option<String>,
    keep_id: String,
    tail_limit: f64,
    failures: usize,
    handle: tokio::task::JoinHandle<Result<String, String>>,
}

fn precomputed_registry() -> &'static std::sync::Mutex<HashMap<String, PrecomputedSummary>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<HashMap<String, PrecomputedSummary>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// TS `heldIndex`: where a held summary's tail starts in the current window,
/// or -1 when the window's first message changed (a compaction or revert
/// since replaced its start).
fn held_index(held: &PrecomputedSummary, window: &[&SessionMessageInfo]) -> Option<usize> {
    if held.first_id.as_deref() != window.first().map(|m| m.id()) {
        return None;
    }
    window.iter().position(|m| m.id() == held.keep_id)
}

/// TS `tailTokens`: estimated `messageToText` size of every message from
/// `index` on (the verbatim tail a swapped-in summary would keep).
fn tail_tokens(window: &[&SessionMessageInfo], index: usize) -> f64 {
    let text = window[index..]
        .iter()
        .map(|message| message_to_text(message))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    token_estimate(&text) as f64
}

fn tail_limit(budget: f64) -> f64 {
    (budget * PRECOMPUTED_TAIL_SHARE).floor()
}

/// TS `cacheLifetime`: `cache.ttl` ("5m"/"1h"/…) or the 5-minute default.
fn cache_lifetime_ms(ttl: Option<&str>) -> i64 {
    let Some(ttl) = ttl else { return CACHE_LIFETIME_MS };
    let Some(unit_start) = ttl.find(|c: char| !c.is_ascii_digit()) else {
        return CACHE_LIFETIME_MS;
    };
    let (digits, unit) = ttl.split_at(unit_start);
    let Ok(amount) = digits.parse::<i64>() else {
        return CACHE_LIFETIME_MS;
    };
    let factor = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return CACHE_LIFETIME_MS,
    };
    amount * factor
}

fn model_ref_value(model_ref: &opencode_api_types::ModelRef) -> serde_json::Value {
    serde_json::to_value(model_ref).unwrap_or(serde_json::Value::Null)
}

/// TS `SessionCompaction.calculateCeiling` + `inputWindow`.
fn compaction_ceiling(limit: &opencode_api_types::ModelInfoLimit, buffer: Option<&serde_json::Value>) -> f64 {
    let window = match (limit.input, limit.context) {
        (Some(i), c) if c > 0 => i.min(c) as f64,
        (i, c) => (i.unwrap_or(c)) as f64,
    };
    if window <= 0.0 {
        return f64::INFINITY;
    }
    let tokens: Option<f64> = match buffer {
        Some(serde_json::Value::String(text)) => {
            text.trim_end_matches('%').parse::<f64>().ok().map(|pct| (window * pct / 100.0).round())
        }
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        _ => None,
    };
    if let Some(tokens) = tokens
        && tokens < window
    {
        return window - tokens;
    }
    let reserve = (window * 0.15).floor().max(if window >= 32_000.0 { 16_000.0 } else { 0.0 });
    window - reserve
}

/// TS `estimatePrompt` total (measured anchor tokens + estimated rest by
/// characters/4, the preview's existing rough estimator shape).
fn estimate_prompt_total(messages: &[SessionMessageInfo], model_ref: &ModelRef) -> f64 {
    // TS `estimatePrompt` runs over the loaded history (from the latest
    // completed compaction), anchored at the last measured assistant in
    // that window: measured = its token total, estimated = the messages
    // after it (the anchor's own local tool results included, its own
    // assistant text excluded). Without an anchor the whole window is
    // estimated by characters.
    let chronological: Vec<&SessionMessageInfo> = runner_window(messages);
    let anchor_idx = chronological.iter().rposition(|m| match m {
        SessionMessageInfo::Assistant(a) => {
            a.model.provider_id == model_ref.provider_id
                && a.model.id == model_ref.id
                && a.error.is_none()
                && a.tokens.as_ref().is_some_and(|t| t.input + t.cache.read + t.cache.write > 0.0)
        }
        _ => false,
    });
    match anchor_idx {
        Some(idx) => {
            let anchor = match chronological[idx] {
                SessionMessageInfo::Assistant(a) => a,
                _ => return chronological.iter().map(|m| estimate_message_chars(m) as f64 / 4.0).sum(),
            };
            let t = anchor.tokens.as_ref().unwrap();
            let measured = t.input + t.cache.read + t.cache.write + t.output + t.reasoning;
            let estimated: f64 = chronological[idx + 1..].iter().map(|m| estimate_message_chars(m) as f64 / 4.0).sum();
            measured + estimated
        }
        None => chronological.iter().map(|m| estimate_message_chars(m) as f64 / 4.0).sum(),
    }
}

fn estimate_message_chars(m: &SessionMessageInfo) -> usize {
    match m {
        SessionMessageInfo::User(u) => u.text.len(),
        SessionMessageInfo::Synthetic(s) => s.text.len(),
        SessionMessageInfo::Assistant(a) => a
            .content
            .iter()
            .map(|c| match c {
                SessionMessageAssistantContentItem::Text(t) => t.text.len(),
                SessionMessageAssistantContentItem::Reasoning(r) => r.text.len(),
                _ => 0,
            })
            .sum(),
        SessionMessageInfo::Compaction(c) => c.summary().unwrap_or("").len(),
        _ => 0,
    }
}

/// TS `due()` subset: last message is not a fresh completed compaction and
/// the estimate reaches the ceiling (settings.auto gates).
fn auto_compaction_due(messages: &[SessionMessageInfo], ceiling: f64, model_ref: &ModelRef) -> bool {
    // messages are newest-first in the store
    if let Some(SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(_))) = messages.first() {
        return false;
    }
    estimate_prompt_total(messages, model_ref) >= ceiling
}

/// TS `hooks.trigger("session", "experimental.idle", {sessionID, background})`:
/// fire each loaded plugin's `experimental.idle` callbacks in order. The
/// preview lists no outstanding background work (jobs are settled inline),
/// so `background` is empty. Errors are swallowed like the other hook paths.
static IDLE_HOOK_IN_FLIGHT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

async fn fire_session_idle_hooks(root: &str, session_id: &str) {
    // One flight per session: input admitted by the idle hook wakes the
    // session, which must not re-fire the hook in a loop (TS fires it once
    // per between-turns boundary of an execution). The guard is released
    // at the start of a drain carrying real user input (see drain entry),
    // so hook-admitted wakes never re-fire it.
    {
        let set = IDLE_HOOK_IN_FLIGHT.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
        let mut guard = set.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.insert(session_id.to_owned()) {
            return;
        }
    }
    let payload = serde_json::json!({ "sessionID": session_id, "background": [] });
    let plugins: Vec<_> = super::plugin::loaded_locals(root)
        .await
        .into_iter()
        .filter(|plugin| plugin.session_hooks.iter().any(|h| h == "experimental.idle"))
        .collect();
    if plugins.is_empty() {
        return;
    }
    // Fire-and-forget on a blocking thread: the hook may await host
    // effects that re-enter this session, so the drain must not wait on
    // it (TS runs the hook inline on its own execution, not nested in a
    // VM call). Awaiting here would deadlock against the busy session.
    let _ = std::thread::Builder::new().name("opencode-idle-hook".into()).spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
        let Ok(runtime) = runtime else { return };
        runtime.block_on(async move {
            for plugin in plugins {
                let _ = plugin.call_hook("experimental.idle", payload.clone()).await;
            }
        });
    });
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
    // New execution boundary: real user input releases the idle-hook
    // flight guard so the hook can fire again at the next between-turns.
    // Synthetic-only wakes (the hook's own admissions) keep it held.
    if let Some(set) = IDLE_HOOK_IN_FLIGHT.get() {
        let delivered_user = match store.messages(session_id).await {
            Ok(Some(messages)) => messages.iter().any(|message| {
                matches!(message, SessionMessageInfo::User(_)) && delivered.iter().any(|id| id == message.id())
            }),
            _ => false,
        };
        if delivered_user && let Ok(mut guard) = set.lock() {
            guard.remove(session_id);
        }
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
    // Manual compaction control delivered in this batch: summarize now
    // (TS `SessionCompaction.compact` manual path), persist the completed
    // checkpoint, and finish this drain — later steps replay from it.
    {
        let current = store.messages(session_id).await.map_err(|error| error.to_string())?;
        let compaction_ids: Vec<String> = current
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|m| match m {
                SessionMessageInfo::Compaction(SessionMessageCompaction::Running(running))
                    if delivered.iter().any(|id| id == &running.id.0) =>
                {
                    Some(running.id.0.clone())
                }
                _ => None,
            })
            .collect();
        if let Some(input_id) = compaction_ids.first() {
            run_manual_compaction(
                store,
                client,
                config,
                session_id,
                opencode_api_types::SessionMessageCompactionRunningReason::Manual,
                Some(input_id),
                bus,
            )
            .await?;
            return Ok(DrainOutcome::Idle);
        }
    }
    let Some(model_ref) = session.model.clone() else {
        return Err(format!("Session {session_id} has no model configured"));
    };
    let model = build_model_for(session.location.directory.as_str(), &model_ref, config).await?;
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
    // TS `SessionRunnerRetry.make`: one policy (attempt counter +
    // schedule) for the whole drain, reset only by a fresh drain.
    let mut retry_policy = RetryPolicy::new();
    // TS `recoverOverflow`: one overflow compaction per drain; a second
    // rejection after it fails the step instead of compacting again.
    let mut recover_overflow = true;
    loop {
        if *interrupted.borrow() {
            outcome = SessionInfoOutcome::Interrupted;
            break;
        }
        SUPPRESS_STEP_PUBLICATION.with(|flag| flag.set(continuation_step));
        // TS auto compaction (`runner/llm.ts` runStep): before the step,
        // when the estimate reaches the ceiling, summarize first.
        {
            let auto_enabled = config.pointer("/compaction/auto").and_then(|v| v.as_bool()).unwrap_or(true);
            if auto_enabled {
                let root = session.location.directory.as_str();
                if let Ok(models) = super::catalogs::all_models_for(root, store).await
                    && let Some(info) =
                        models.iter().find(|m| m.provider_id == model_ref.provider_id && m.id == model_ref.id)
                {
                    let ceiling = compaction_ceiling(&info.limit, config.pointer("/compaction/buffer"));
                    let current = store.messages(session_id).await.ok().flatten().unwrap_or_default();
                    if auto_compaction_due(&current, ceiling, &model_ref) {
                        let _ = run_manual_compaction(
                            store,
                            client,
                            config,
                            session_id,
                            opencode_api_types::SessionMessageCompactionRunningReason::Auto,
                            None,
                            bus,
                        )
                        .await;
                    } else {
                        // TS `runStep`: compaction did not fire, so a
                        // background summary starts before the step when
                        // the context nears the ceiling.
                        precompute_compaction(store, client, bus, config, session_id, &current, &model_ref, ceiling)
                            .await;
                    }
                }
            }
        }
        let mut messages = store
            .messages(session_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("Session not found: {session_id}"))?;
        // TS `loadContext`: after a compaction (or a completed `execute`),
        // the Code Mode REPL is empty; publish the reset notice once and
        // reload so the step sees it. The preview keeps no live REPL
        // snapshot, so emptiness is assumed whenever the notice is due.
        {
            let chronological: Vec<&SessionMessageInfo> = messages.iter().rev().collect();
            if needs_empty_notice(&chronological) {
                let mut metadata = IndexMap::new();
                metadata.insert("notice".to_owned(), serde_json::json!("repl-reset"));
                let synthetic = SessionMessageInfo::Synthetic(opencode_api_types::SessionMessageSynthetic {
                    id: format!("msg_{}", opencode_api::id::ascending()).into(),
                    metadata: Some(metadata),
                    time: opencode_api_types::SessionInboxUserTime { created: now_ms() as f64 },
                    text: REPL_EMPTY_NOTICE.to_owned(),
                    description: Some("Code Mode REPL reset".to_owned()),
                    r#type: Default::default(),
                });
                let _ = store.append_message(session_id, synthetic.clone()).await;
                super::event_bus::publish_synthetic(
                    bus,
                    session_id,
                    REPL_EMPTY_NOTICE,
                    Some("Code Mode REPL reset"),
                    Some(&synthetic),
                );
                messages = store
                    .messages(session_id)
                    .await
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| format!("Session not found: {session_id}"))?;
            }
        }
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
        let history_messages = history(&messages, &input_modalities);
        let mut model = model.clone();
        // TS builtin `model.request` hooks for OpenAI ChatGPT sign-ins
        // (`openai.ts` legacy + `chatgpt.ts` token-sharing): session
        // affinity headers per step; legacy ChatGPT also rewrites an
        // `api.openai.com` origin to the Codex backend (rebuild once,
        // like the retry-401 path). Affine session = parent, else fork
        // source, else self (`SessionAffinity.get`).
        let openai_variant: Option<(&str, Option<String>)> = if model_ref.provider_id.as_str() == "openai" {
            super::integration::openai_chatgpt_variant(store).await
        } else {
            None
        };
        let openai_affinity = session
            .parent_id
            .as_ref()
            .map(|parent| parent.0.as_str().to_owned())
            .or_else(|| session.fork.as_ref().map(|fork| fork.session_id.0.as_str().to_owned()))
            .unwrap_or_else(|| session_id.to_owned());
        if matches!(openai_variant, Some(("legacy", _))) {
            let origin_is_openai = model
                .base_url()
                .and_then(|url| opencode_api_types::js::parse_url(url).ok())
                .is_some_and(|url| url.origin().ascii_serialization() == "https://api.openai.com");
            if origin_is_openai {
                let mut patched = config.clone();
                if let Some(slot) = patched.pointer_mut("/providers/openai/settings/baseURL") {
                    *slot = serde_json::json!("https://chatgpt.com/backend-api/codex");
                }
                if let Ok(rebuilt) = build_model_for(session.location.directory.as_str(), &model_ref, &patched).await {
                    model = rebuilt;
                }
            }
        }
        // TS `model.request` hook (session scope): plugins may rewrite the
        // request baseURL/headers for this call. The preview applies a
        // changed baseURL by rebuilding the model, and headers onto the
        // request; model identity and the session selection stay put.
        let mut request_headers: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        {
            let root = session.location.directory.as_str();
            let base_url = model.base_url().unwrap_or_default().to_owned();
            let mut payload = serde_json::json!({
                "sessionID": session_id,
                "agent": agent,
                "model": { "providerID": model_ref.provider_id.as_str(), "id": model_ref.id.as_str() },
                "kind": "primary",
                "baseURL": base_url,
                "headers": {},
            });
            for plugin in super::plugin::loaded_locals(root).await {
                if plugin.session_hooks.iter().any(|h| h == "model.request") {
                    if let Ok(mutated) = plugin.call_hook("model.request", payload.clone()).await {
                        payload = mutated;
                    }
                }
            }
            if let Some(headers) = payload.get("headers").and_then(|v| v.as_object()) {
                for (key, value) in headers {
                    if let Some(text) = value.as_str() {
                        request_headers.insert(key.clone(), text.to_owned());
                    }
                }
            }
            let new_base = payload.get("baseURL").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            if !new_base.is_empty() && new_base != model.base_url().unwrap_or_default() {
                let mut patched = config.clone();
                if let Some(slot) =
                    patched.pointer_mut(&format!("/providers/{}/settings/baseURL", model_ref.provider_id.as_str()))
                {
                    *slot = serde_json::json!(new_base);
                }
                if let Ok(rebuilt) = build_model_for(root, &model_ref, &patched).await {
                    model = rebuilt;
                }
            }
        }
        let mut request = Request::messages(model.clone(), history_messages.clone())
            .system_parts(system_slices.iter().map(|(_, _, text)| SystemPart::new(text.clone())))
            .tools(tools.clone());
        for (key, value) in &request_headers {
            request.http.headers.insert(key.clone(), value.clone());
        }
        match openai_variant {
            Some(("legacy", account_id)) => {
                request.http.headers.insert("originator".into(), "opencode".into());
                request.http.headers.insert("session-id".into(), openai_affinity);
                if let Some(account_id) = account_id.filter(|value| !value.is_empty()) {
                    request.http.headers.insert("chatgpt-account-id".into(), account_id);
                }
            }
            Some(("sharing", _)) => {
                request.http.headers.insert("session-id".into(), openai_affinity);
                request.http.headers.insert("thread-id".into(), session_id.to_owned());
                request.http.headers.insert("x-client-request-id".into(), session_id.to_owned());
            }
            _ => {}
        }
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
        // One logical step: TS retries a failed stream before any
        // output through `ModelRetry.policy` + the `session.retry`
        // hook (same assistant id; intermediate attempts never persist).
        let fold = loop {
            let attempt_fold =
                run_step(client, request.clone(), &mut interrupted, bus, session_id, &assistant_id).await;
            let retry_decision = if attempt_fold.stopped || attempt_fold.failure.is_none() {
                None
            } else if !(attempt_fold.text.is_empty()
                && attempt_fold.reasoning.is_empty()
                && attempt_fold.tools.is_empty()
                && attempt_fold.first_token.is_none())
            {
                None
            } else {
                match &attempt_fold.failure_error {
                    Some(error)
                        if !error.is_context_overflow() && !error.is_payload_too_large() && !error.is_media_limit() =>
                    {
                        let proposed = error.is_retryable();
                        match retry_policy.next(error, proposed) {
                            Some((attempt_no, delay_ms, base_retry)) => {
                                let mut decision_retry = base_retry;
                                let mut decision_delay = delay_ms;
                                // Plugin `session.retry` hooks (mutable decision).
                                let hook_error =
                                    structured_error("unknown", attempt_fold.failure.as_deref().unwrap_or_default());
                                let hook_error =
                                    SessionStructuredError { status: error.status().map(i64::from), ..hook_error };
                                let payload = serde_json::json!({
                                    "sessionID": session_id,
                                    "agent": agent,
                                    "model": { "providerID": model_ref.provider_id.as_str(), "id": model_ref.id.as_str() },
                                    "error": serde_json::to_value(&hook_error).unwrap_or(serde_json::Value::Null),
                                    "attempt": attempt_no,
                                    "decision": if decision_retry {
                                        serde_json::json!({ "retry": true, "delay": decision_delay })
                                    } else {
                                        serde_json::json!({ "retry": false })
                                    },
                                });
                                for plugin in super::plugin::loaded_locals(session.location.directory.as_str())
                                    .await
                                    .iter()
                                    .filter(|p| p.hooks.iter().any(|h| h == "retry"))
                                {
                                    if let Ok(mutated) = plugin.call_hook("retry", payload.clone()).await
                                        && let Some(decision) = mutated.get("decision")
                                    {
                                        match decision.get("retry").and_then(|v| v.as_bool()) {
                                            Some(true) => {
                                                decision_retry = true;
                                                if let Some(delay) = decision.get("delay").and_then(|v| v.as_i64())
                                                    && delay >= 0
                                                {
                                                    decision_delay = delay;
                                                }
                                            }
                                            Some(false) => decision_retry = false,
                                            None => {}
                                        }
                                    }
                                }
                                // Builtin Snowflake retry hook (TS plugin
                                // `opencode.provider.snowflake.cortex`):
                                // second attempt on a 401 force-refreshes
                                // the active credential and retries now.
                                let mut refreshed_access: Option<String> = None;
                                if model_ref.provider_id.as_str() == "snowflake-cortex"
                                    && error.status() == Some(401)
                                    && attempt_no == 2
                                {
                                    refreshed_access = super::integration::snowflake_retry_hook(store).await;
                                    if refreshed_access.is_some() {
                                        decision_retry = true;
                                        decision_delay = 0;
                                    }
                                }
                                // Builtin Google AI Plan retry hooks (TS
                                // `opencode.provider.google-ai-plan`): 503/504
                                // get Google's two retries (2s, then 4s);
                                // a 401 on attempt 2 force-refreshes the
                                // plan credential (CAS on the rejected
                                // access token) and retries immediately.
                                if model_ref.provider_id.as_str() == "google-ai-plan" {
                                    if decision_retry && matches!(error.status(), Some(503 | 504)) {
                                        decision_delay = if attempt_no > 3 {
                                            decision_delay
                                        } else {
                                            2_000 * (1 << (attempt_no - 2).max(0))
                                        };
                                        if attempt_no > 3 {
                                            decision_retry = false;
                                        }
                                    }
                                    if error.status() == Some(401) && attempt_no == 2 {
                                        let rejected = config
                                            .get("providers")
                                            .and_then(|providers| providers.get("google-ai-plan"))
                                            .and_then(|provider| provider.get("settings"))
                                            .and_then(|settings| settings.get("apiKey"))
                                            .and_then(serde_json::Value::as_str)
                                            .unwrap_or_default()
                                            .to_owned();
                                        if let Some(access) =
                                            super::integration::google_retry_hook(store, &rejected).await
                                        {
                                            refreshed_access = Some(access);
                                            decision_retry = true;
                                            decision_delay = 0;
                                        }
                                    }
                                }
                                decision_retry.then_some((attempt_no, decision_delay, hook_error, refreshed_access))
                            }
                            None => None,
                        }
                    }
                    _ => None,
                }
            };
            match retry_decision {
                Some((attempt_no, delay_ms, hook_error, refreshed_access)) => {
                    let at = now_ms() + delay_ms;
                    publish(
                        bus,
                        session_id,
                        &assistant_id,
                        StepEvent::RetryScheduled { attempt: attempt_no, at, error: hook_error },
                    );
                    tokio::select! {
                        biased;
                        _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms.max(0) as u64)) => {}
                        _ = interrupted.wait_for(|stop| *stop) => {
                            // Interrupted while waiting: TS settles the
                            // assistant in place; fall through with the
                            // failed fold so it persists as the failure.
                            break attempt_fold;
                        }
                    }
                    if *interrupted.borrow() {
                        break attempt_fold;
                    }
                    // TS reprepares provider settings from the refreshed
                    // credential on each attempt (`credentialSettings`):
                    // rebuild the model with the new access token.
                    if let Some(access) = &refreshed_access
                        && let Some(provider) =
                            config.get("providers").and_then(|providers| providers.get(model_ref.provider_id.as_str()))
                    {
                        let mut patched = config.clone();
                        if let Some(settings) =
                            patched.pointer_mut(&format!("/providers/{}/settings", model_ref.provider_id.as_str()))
                        {
                            settings["apiKey"] = serde_json::json!(access);
                        }
                        let _ = provider;
                        if let Ok(rebuilt) =
                            build_model_for(session.location.directory.as_str(), &model_ref, &patched).await
                        {
                            model = rebuilt;
                            request = Request::messages(model.clone(), history_messages.clone())
                                .system_parts(system_slices.iter().map(|(_, _, text)| SystemPart::new(text.clone())))
                                .tools(tools.clone());
                        }
                    }
                    continue;
                }
                None => break attempt_fold,
            }
        };
        // TS `step.ts` overflow recovery: the provider rejected the
        // request as too long before any output started. Compact
        // (`reason:"overflow"`, which swaps in a held summary or
        // summarizes as text) and take the step again from the new
        // history, without persisting the failed attempt.
        {
            let no_output = fold.text.is_empty()
                && fold.reasoning.is_empty()
                && fold.tools.is_empty()
                && fold.first_token.is_none()
                && !fold.stopped;
            let overflow_error: Option<&opencode_ai::AiError> = match &fold.failure_error {
                Some(error) if no_output && (error.is_context_overflow() || error.is_payload_too_large()) => {
                    Some(error)
                }
                _ => None,
            };
            if overflow_error.is_some() && recover_overflow {
                let auto_enabled = config.pointer("/compaction/auto").and_then(|v| v.as_bool()).unwrap_or(true);
                if auto_enabled {
                    recover_overflow = false;
                    let _ = compact_session(
                        store,
                        client,
                        config,
                        session_id,
                        opencode_api_types::SessionMessageCompactionRunningReason::Auto,
                        None,
                        bus,
                        "overflow",
                    )
                    .await;
                    continue;
                }
            }
        }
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
        // TS `Outcome.Completed`: the session is about to go idle, which
        // leaves the background summary time to finish — precompute from
        // the settled history before this drain ends.
        if !needs_continuation || split_final_text || steps_left == 0 {
            // TS `experimental.idle`: the session would go idle after model
            // work; plugins may admit input to keep this execution going.
            // Fires only on a between-turns boundary (not for steps-left
            // exhaustion with continuation pending).
            if !needs_continuation && !split_final_text {
                fire_session_idle_hooks(session.location.directory.as_str(), session_id).await;
            }
            if !needs_continuation {
                let finished = store.messages(session_id).await.ok().flatten().unwrap_or_default();
                let root = session.location.directory.as_str();
                if let Ok(models) = super::catalogs::all_models_for(root, store).await
                    && let Some(info) =
                        models.iter().find(|m| m.provider_id == model_ref.provider_id && m.id == model_ref.id)
                {
                    let ceiling = compaction_ceiling(&info.limit, config.pointer("/compaction/buffer"));
                    precompute_compaction(store, client, bus, config, session_id, &finished, &model_ref, ceiling).await;
                }
            }
            break;
        }
        continuation_step = true;
    }

    let _ = stepped;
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
    let model = build_model_for(session.location.directory.as_str(), &model_ref, config).await?;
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
    // TS `store.lastModel`: the model of the session's latest assistant
    // step (by seq), used when neither the session nor the title agent
    // names a model — before the global fallback.
    let last_model = match store.context_usage_data(session_id).await {
        Ok(data) => data.and_then(|usage| usage.last_model),
        Err(_) => None,
    };
    // Primary: runner select without the unavailable-error branch (TS resolveModel orElse undefined).
    let select_primary = |session_model: &Option<ModelRef>, agent_model: &Option<ModelRef>| -> Option<ModelRef> {
        if let Some(reference) = session_model {
            return find_info(reference).map(|_| reference.clone());
        }
        if let Some(reference) = agent_model {
            return find_info(reference).map(|_| reference.clone());
        }
        if let Some(reference) = &last_model
            && find_info(reference).is_some()
        {
            return Some(reference.clone());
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
        failure_error: None,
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
        Failed(opencode_ai::AiError),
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
    let is_google_ai_plan = request.model.provider().as_str() == "google-ai-plan";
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
            Err(error) => Opened::Failed(error),
        },
        _ = interrupted.wait_for(|stop| *stop) => {
            fold.stopped = true;
            Opened::Stopped
        }
    };
    let mut stream = match opened {
        Opened::Stream(stream) => stream,
        Opened::Failed(error) => {
            let error = if is_google_ai_plan { map_google_ai_plan_error_body(error) } else { error };
            fold.failure = Some(error.to_string());
            fold.failure_error = Some(error);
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
                let error = if is_google_ai_plan { map_google_ai_plan_error_body(error) } else { error };
                fold.failure = Some(error.to_string());
                fold.failure_error = Some(error);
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
    RetryScheduled {
        attempt: i64,
        at: i64,
        error: SessionStructuredError,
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
        StepEvent::RetryScheduled { attempt, at, error } => serde_json::to_string(&SessionRetryScheduled {
            id: event_id(),
            created: now_ms() as f64,
            metadata: None,
            r#type: Default::default(),
            durable: created_durable(session_id),
            location: None,
            data: SessionRetryScheduledData {
                session_id: session_id.into(),
                assistant_message_id: assistant_id.into(),
                attempt,
                at,
                error,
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

    fn retry_network_error(code: &str, message: &str) -> opencode_ai::AiError {
        opencode_ai::AiError::new(
            opencode_ai::AiErrorReason::Network {
                transport: opencode_ai::TransportType::Http,
                operation: opencode_ai::TransportOperation::Request,
                url: Some("http://127.0.0.1:9/v1/chat/completions".into()),
                phase: None,
                delivery: None,
                recovery: None,
            },
            message,
        )
        .with_code(Some(code.to_owned()))
    }

    #[test]
    fn retry_policy_unreachable_window_and_separate_budget() {
        // Mirror of TS `session-runner-retry.test.ts`: unreachable
        // failures retry for an hour with gaps ≤30s and never spend
        // the general allowance; refused stays on the general budget.
        let dns = retry_network_error("ENOTFOUND", "getaddrinfo ENOTFOUND opencode.ai");
        assert!(retry_error_is_unreachable(&dns));
        let refused = retry_network_error("ECONNREFUSED", "Unable to connect");
        assert!(!retry_error_is_unreachable(&refused));

        let mut policy = RetryPolicy::new();
        let started = 1_000_000i64;
        let mut now = started;
        let mut delays: Vec<i64> = Vec::new();
        loop {
            match policy.next_at(&dns, true, now) {
                Some((_, delay, true)) => {
                    delays.push(delay);
                    now += delay;
                }
                _ => break,
            }
        }
        assert!(delays.len() > 100, "unreachable decisions: {}", delays.len());
        assert!(delays.iter().all(|d| *d <= UNREACHABLE_GAP_MAX_MS));
        let waited = now - started;
        assert!(waited >= UNREACHABLE_WINDOW_MS, "waited {waited}");
        assert!(waited <= UNREACHABLE_WINDOW_MS + UNREACHABLE_GAP_MAX_MS, "waited {waited}");

        // The general allowance is untouched by unreachable failures.
        let internal = opencode_ai::AiError::new(
            opencode_ai::AiErrorReason::Provider { problem: opencode_ai::ProviderProblem::Internal, retry_after: None },
            "internal",
        );
        let results: Vec<bool> =
            (0..11).map(|_| policy.next_at(&internal, true, now).is_some_and(|(_, _, retry)| retry)).collect();
        assert_eq!(results, [true, true, true, true, true, true, true, true, true, true, false]);

        // ECONNREFUSED stays on the general allowance (10 and out) —
        // and text-only DNS failures (reqwest shape) count as unreachable.
        let refused_msg = retry_network_error(
            "",
            "error sending request: dns error: failed to lookup address information: Name or service not known",
        );
        assert!(retry_error_is_unreachable(&refused_msg));
        let mut refused_policy = RetryPolicy::new();
        let refused_results: Vec<bool> = (0..11)
            .map(|_| refused_policy.next_at(&refused, true, started).is_some_and(|(_, _, retry)| retry))
            .collect();
        assert_eq!(refused_results, [true, true, true, true, true, true, true, true, true, true, false]);
    }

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
