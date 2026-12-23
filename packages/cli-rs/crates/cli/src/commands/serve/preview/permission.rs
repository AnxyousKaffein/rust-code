//! Permission requests (`Permission` service subset): pending registry with
//! `ask` evaluation (configured policy first, saved approvals as fallback),
//! `permission.asked`/`permission.replied` events, and standalone asks that
//! settle on session deletion.

use std::sync::Arc;

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use indexmap::IndexMap;
use opencode_api_types::{
    ConflictError, PermissionEffect, PermissionNotFoundError, PermissionRequest, PermissionRule,
    PermissionSavedNotFoundError, PermissionSource, SessionID, SessionNotFoundError, TaggedError,
};
use opencode_util::error;
use serde::Deserialize;
use tokio::sync::{Mutex, Notify};

use super::event_bus::EventBus;
use super::json;
use super::session_store::Store;

#[derive(Clone)]
pub(super) struct Pending {
    request: PermissionRequest,
    settled: Arc<Notify>,
    /// The reply that settled this request (`once`/`always`/`reject`), set
    /// before `settled` fires so waiters can read the outcome.
    decision: Arc<Mutex<Option<String>>>,
}

static PENDING: std::sync::OnceLock<Mutex<IndexMap<String, Pending>>> = std::sync::OnceLock::new();

fn pending() -> &'static Mutex<IndexMap<String, Pending>> {
    PENDING.get_or_init(|| Mutex::new(IndexMap::new()))
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn missing_request(request_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        PermissionNotFoundError {
            tag: PermissionNotFoundError::TAG.into(),
            request_id: request_id.to_owned(),
            message: format!("Permission request not found: {request_id}"),
        },
    )
}

pub(super) fn missing_session_reply(session_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        SessionNotFoundError {
            tag: SessionNotFoundError::TAG.into(),
            session_id: session_id.to_owned(),
            message: format!("Session not found: {session_id}"),
        },
    )
}

fn wildcard_match(input: &str, pattern: &str) -> bool {
    // Port of TS `Wildcard.match` (same copy as runner.rs).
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
    if pat_owned.ends_with(" *") {
        let cut = pat_owned.len() - 2;
        let head: String = pat_owned[..cut].chars().map(|c| regex::escape(&c.to_string())).collect();
        regex = format!("^{head}( .*)?$");
    } else {
        regex.push('$');
    }
    regex::Regex::new(&regex).is_ok_and(|re| re.is_match(&normalized))
}

fn matches_action(rule: &PermissionRule, action: &str) -> bool {
    // `artifact_publish` is only granted by rules naming it explicitly.
    if rule.effect == PermissionEffect::Allow && rule.action != action && action == "artifact_publish" {
        return false;
    }
    wildcard_match(action, &rule.action)
}

/// MCP App permission gate (TS `McpTool.appCall` `ask`): the built-in allow-all
/// layer of the session ruleset resolves the common case; an explicit deny or an
/// unresolved ask refuses back to the view instead of blocking on UI.
pub(super) fn app_permission_refusal(ruleset: &[PermissionRule], action: &str) -> Result<(), String> {
    match evaluate_rules(ruleset, action, "*") {
        Some(PermissionEffect::Allow) => Ok(()),
        Some(PermissionEffect::Deny) => Err(format!("Permission denied: {action}")),
        _ => Err("The user declined the request".into()),
    }
}

fn evaluate_rules(rules: &[PermissionRule], action: &str, resource: &str) -> Option<PermissionEffect> {
    rules
        .iter()
        .rev()
        .find(|rule| matches_action(rule, action) && wildcard_match(resource, &rule.resource))
        .map(|rule| rule.effect.clone())
}

/// `evaluateAll` over configured rules with saved approvals as ask-only fallback.
fn evaluate_all(
    base: &[PermissionRule],
    saved: &[PermissionRule],
    action: &str,
    resources: &[String],
) -> PermissionEffect {
    let mut any_deny = false;
    let mut any_ask = false;
    for resource in resources {
        let base_effect = evaluate_rules(base, action, resource);
        let effect = match &base_effect {
            Some(PermissionEffect::Ask) | None => evaluate_rules(saved, action, resource)
                .filter(|effect| *effect != PermissionEffect::Ask)
                .or_else(|| base_effect.clone()),
            other => other.clone(),
        }
        .unwrap_or(PermissionEffect::Ask);
        match effect {
            PermissionEffect::Deny => any_deny = true,
            PermissionEffect::Ask => any_ask = true,
            _ => {}
        }
    }
    if any_deny {
        return PermissionEffect::Deny;
    }
    if any_ask {
        return PermissionEffect::Ask;
    }
    PermissionEffect::Allow
}

fn without_undefined(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .filter(|(_, item)| !item.is_null())
                .map(|(key, item)| (key.clone(), without_undefined(item)))
                .collect(),
        ),
        serde_json::Value::Array(items) => serde_json::Value::Array(items.iter().map(without_undefined).collect()),
        other => other.clone(),
    }
}

pub(super) fn clean_metadata(
    metadata: Option<&IndexMap<String, serde_json::Value>>,
) -> Option<IndexMap<String, serde_json::Value>> {
    metadata.map(|values| {
        let value = serde_json::Value::Object(values.iter().map(|(key, item)| (key.clone(), item.clone())).collect());
        match without_undefined(&value) {
            serde_json::Value::Object(map) => map.into_iter().collect(),
            _ => IndexMap::new(),
        }
    })
}

#[derive(Clone, Default)]
pub(super) struct AskInput {
    pub id: Option<Option<String>>,
    pub action: String,
    pub resources: Vec<String>,
    pub save: Option<Vec<String>>,
    pub metadata: Option<IndexMap<String, serde_json::Value>>,
    pub source: Option<PermissionSource>,
    pub agent: Option<Option<String>>,
}

pub(super) async fn decode_ask(body: Incoming) -> Result<AskInput, String> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default, deserialize_with = "present")]
        id: Option<Option<String>>,
        action: String,
        resources: Vec<String>,
        #[serde(default, deserialize_with = "present")]
        save: Option<Option<Vec<String>>>,
        #[serde(default, deserialize_with = "present")]
        metadata: Option<Option<IndexMap<String, serde_json::Value>>>,
        #[serde(default, deserialize_with = "present")]
        source: Option<Option<PermissionSource>>,
        #[serde(default, deserialize_with = "present")]
        agent: Option<Option<String>>,
    }
    let raw: Raw = decode(body).await?;
    Ok(AskInput {
        id: raw.id,
        action: raw.action,
        resources: raw.resources,
        save: raw.save.flatten(),
        metadata: raw.metadata.flatten(),
        source: raw.source.flatten(),
        agent: raw.agent,
    })
}

/// One managed policy statement with the message a denial shows (TS
/// `ManagedPolicy.statements`: documents reversed so earliest-loaded wins,
/// each policy carrying its document's block message).
#[derive(Clone)]
pub(super) struct PolicyStatement {
    pub action: String,
    pub resource: String,
    pub effect: PermissionEffect,
    pub message: String,
}

/// TS `ManagedPolicy.statements` over the preview's config entries. The
/// preview has no integration-document subtype/organization in scope, so
/// every statement carries the plain configuration message.
pub(super) fn policy_statements(entries: &[opencode_api_types::ConfigEntry]) -> Vec<PolicyStatement> {
    let mut statements = Vec::new();
    for entry in entries.iter().rev() {
        let opencode_api_types::ConfigEntry::Document(document) = entry else {
            continue;
        };
        for policy in document.info.policies.as_deref().unwrap_or(&[]) {
            statements.push(PolicyStatement {
                action: policy.action.as_str().to_owned(),
                resource: policy.resource.clone(),
                effect: match policy.effect.as_str() {
                    "deny" => PermissionEffect::Deny,
                    _ => PermissionEffect::Allow,
                },
                message: "Blocked by configuration policy".into(),
            });
        }
    }
    statements
}

/// Load the managed policy statements for `root` (full config fold).
pub(super) async fn statements_for(root: &str) -> Vec<PolicyStatement> {
    match super::startup::entries_for(root).await {
        Ok(entries) => policy_statements(&entries),
        Err(_) => Vec::new(),
    }
}

/// TS `ManagedPolicy.match`: the last matching statement (statements are
/// earliest-loaded last, so `findLast` gives them precedence).
fn policy_match<'a>(policies: &'a [PolicyStatement], action: &str, resource: &str) -> Option<&'a PolicyStatement> {
    policies.iter().rev().find(|policy| policy.action == action && wildcard_match(resource, &policy.resource))
}

/// Effect of `toolPolicy` for one request: `deny` carries the statement
/// message; `ask` forces a fresh decision (`required`).
#[derive(Clone)]
pub(super) enum PolicyDecision {
    Deny { message: String },
    Ask,
}

/// TS `ManagedPolicy.toolPolicy` (Linux: case-sensitive `Wildcard.match`).
pub(super) fn tool_policy(
    policies: &[PolicyStatement],
    action: &str,
    resources: &[String],
    opaque_reason: Option<&str>,
) -> Option<PolicyDecision> {
    for resource in resources {
        if let Some(statement) = policy_match(policies, "tool.use", &format!("{action}:{resource}"))
            && statement.effect == PermissionEffect::Deny
        {
            return Some(PolicyDecision::Deny { message: statement.message.clone() });
        }
    }
    if resources.iter().any(|resource| {
        policy_match(policies, "experimental.tool.auto", &format!("{action}:{resource}"))
            .is_some_and(|statement| statement.effect == PermissionEffect::Deny)
    }) {
        return Some(PolicyDecision::Ask);
    }
    // A shell command the scanner could not analyze requires approval unless
    // a later broad allow lifts earlier shell denies.
    if action == "shell" && opaque_reason.is_some() {
        fn opaque_shell_denied(policies: &[PolicyStatement], action: &str) -> bool {
            policies
                .iter()
                .rev()
                .find(|policy| {
                    policy.action == action
                        && if policy.effect == PermissionEffect::Allow {
                            policy.resource == "*" || policy.resource == "shell:*"
                        } else {
                            policy.resource == "*" || policy.resource.starts_with("shell:")
                        }
                })
                .is_some_and(|policy| policy.effect == PermissionEffect::Deny)
        }
        if opaque_shell_denied(policies, "tool.use") || opaque_shell_denied(policies, "experimental.tool.auto") {
            return Some(PolicyDecision::Ask);
        }
    }
    None
}

/// TS `ManagedPolicy.saveDenied`: any of `resources ++ save` denied by
/// `experimental.permission.save`.
pub(super) fn policy_save_denied(
    policies: &[PolicyStatement],
    action: &str,
    resources: &[String],
    save: Option<&[String]>,
) -> bool {
    resources.iter().chain(save.into_iter().flatten()).any(|resource| {
        policy_match(policies, "experimental.permission.save", &format!("{action}:{resource}"))
            .is_some_and(|statement| statement.effect == PermissionEffect::Deny)
    })
}

/// The outcome of one shared permission evaluation (TS `evaluateInput`
/// result): effect plus the denial message / required flag the request
/// carries.
#[derive(Clone)]
pub(super) struct Evaluation {
    pub effect: PermissionEffect,
    pub message: Option<String>,
    pub required: bool,
    /// `None` when saving is denied (TS strips `save` from the request).
    pub save: Option<Vec<String>>,
}

/// TS `Permission.evaluateInput`: configured deny short-circuits, then
/// `toolPolicy`, then the `permission.evaluate` plugin hooks over the
/// shared event (mutations to `effect`/`message` chain across plugins),
/// then the unattended settlement. The sync core (`evaluate_core`) is the
/// same path without hooks; `evaluate_async` fires them when `root`
/// resolves loaded plugins subscribing to `evaluate`.
pub(super) fn evaluate(
    base: &[PermissionRule],
    saved: &[PermissionRule],
    statements: &[PolicyStatement],
    action: &str,
    resources: &[String],
    save: Option<&[String]>,
    opaque_reason: Option<&str>,
) -> Evaluation {
    evaluate_core(base, saved, statements, action, resources, save, opaque_reason, None)
}

/// One async permission evaluation input (TS `AssertInput` subset the
/// runner and automation paths carry).
#[derive(Clone)]
pub(super) struct EvaluateInput {
    pub session_id: String,
    pub agent: Option<String>,
    pub action: String,
    pub resources: Vec<String>,
    pub save: Option<Vec<String>>,
    pub metadata: Option<IndexMap<String, serde_json::Value>>,
    pub source: Option<PermissionSource>,
}

/// TS `Permission.evaluateInput` with the `permission.evaluate` hook
/// firing (TS `hooks.trigger("permission", "evaluate", event)`): plugins
/// subscribed on `root` see the shared event `{sessionID, agent, action,
/// resources, metadata, source, effect}` and may mutate `effect` /
/// `message`. `unattended` is `None` for an interactive caller (TS
/// `Unattended === undefined`: a forced policy ask stays a required ask)
/// and `Some(rules)` under automation, where the TS settlement applies
/// (`PermissionPolicy.override` re-check when the pre-hook effect was
/// ask, the unattended rules alone otherwise).
pub(super) async fn evaluate_async(
    base: &[PermissionRule],
    saved: &[PermissionRule],
    statements: &[PolicyStatement],
    input: &EvaluateInput,
    opaque_reason: Option<&str>,
    root: &str,
    unattended: Option<&[PermissionRule]>,
) -> Evaluation {
    // Short-circuits before the hook fires (TS lines 251-254).
    if evaluate_rules_all(base, &input.action, &input.resources) == PermissionEffect::Deny {
        return Evaluation { effect: PermissionEffect::Deny, message: None, required: false, save: input.save.clone() };
    }
    let decision = tool_policy(statements, &input.action, &input.resources, opaque_reason);
    if let Some(PolicyDecision::Deny { message }) = &decision {
        return Evaluation {
            effect: PermissionEffect::Deny,
            message: Some(message.clone()),
            required: false,
            save: input.save.clone(),
        };
    }
    let save_denied = policy_save_denied(statements, &input.action, &input.resources, input.save.as_deref());
    let pre_hook = if save_denied {
        evaluate_rules_all(base, &input.action, &input.resources)
    } else {
        evaluate_all(base, saved, &input.action, &input.resources)
    };

    // Fire `permission.evaluate` hooks (TS trigger): shared event object,
    // mutations chain across plugins in registration order.
    let mut event = serde_json::json!({
        "sessionID": input.session_id,
        "action": input.action,
        "resources": input.resources,
        "effect": match pre_hook {
            PermissionEffect::Allow => "allow",
            PermissionEffect::Deny => "deny",
            _ => "ask",
        },
    });
    if let Some(agent) = &input.agent {
        event["agent"] = serde_json::json!(agent);
    }
    if let Some(metadata) = &input.metadata {
        event["metadata"] = serde_json::to_value(metadata).unwrap_or(serde_json::Value::Null);
    }
    if let Some(source) = &input.source {
        event["source"] = serde_json::to_value(source).unwrap_or(serde_json::Value::Null);
    }
    let mut event_effect = pre_hook.clone();
    let mut event_message: Option<String> = None;
    for loaded in permission_hook_owners(root).await {
        match loaded.call_permission_hook(event.clone()).await {
            Ok(mutated) => {
                event = mutated;
                event_effect = match event.get("effect").and_then(serde_json::Value::as_str) {
                    Some("allow") => PermissionEffect::Allow,
                    Some("deny") => PermissionEffect::Deny,
                    Some("ask") => PermissionEffect::Ask,
                    _ => event_effect.clone(),
                };
                event_message = event.get("message").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            }
            Err(_) => {}
        }
    }

    let save = if save_denied { None } else { input.save.clone() };
    let policy_ask = matches!(decision, Some(PolicyDecision::Ask));
    // TS: forced policy ask is required attended; unattended denies with
    // the exact text (unless a hook denied with its own message first).
    if policy_ask && event_effect != PermissionEffect::Deny {
        return match unattended {
            None => Evaluation { effect: PermissionEffect::Ask, message: event_message, required: true, save },
            Some(_) => Evaluation {
                effect: PermissionEffect::Deny,
                message: Some(unattended_message(&input.action)),
                required: false,
                save,
            },
        };
    }
    if event_effect != PermissionEffect::Ask || unattended.is_none() {
        return Evaluation { effect: event_effect, message: event_message, required: false, save };
    }
    // Unattended settlement (TS lines 282-293): when the pre-hook effect
    // was ask, the unattended rules override the effective policy;
    // otherwise the unattended rules alone must allow.
    let Some(unattended) = unattended else {
        return Evaluation { effect: event_effect, message: event_message, required: false, save };
    };
    let settled_allows = if pre_hook == PermissionEffect::Ask {
        // override(effective, unattended): unattended last-match on top.
        let mut layered: Vec<PermissionRule> = if save_denied { base.to_vec() } else { fallback_rules(base, saved) };
        layered.extend(unattended.iter().cloned());
        evaluate_rules_all(&layered, &input.action, &input.resources) == PermissionEffect::Allow
    } else {
        evaluate_rules_all(unattended, &input.action, &input.resources) == PermissionEffect::Allow
    };
    if settled_allows {
        Evaluation { effect: PermissionEffect::Allow, message: None, required: false, save }
    } else {
        Evaluation {
            effect: PermissionEffect::Deny,
            message: Some(unattended_message(&input.action)),
            required: false,
            save,
        }
    }
}

/// Flattened `fallback(base, saved)` for the unattended override check:
/// saved approvals settle base asks only (deny/allow in base preserved),
/// last-match-wins within each layer.
fn fallback_rules(base: &[PermissionRule], saved: &[PermissionRule]) -> Vec<PermissionRule> {
    let mut out: Vec<PermissionRule> = Vec::new();
    for resourceless in [saved, base] {
        out.extend(resourceless.iter().cloned());
    }
    out
}

/// Loaded plugins subscribing to the `permission.evaluate` hook for
/// `root`, in registration order (TS `PluginHooks` trigger order).
async fn permission_hook_owners(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    super::plugin::loaded_all(root)
        .await
        .into_iter()
        .filter(|loaded| loaded.permission_hooks.iter().any(|h| h == "evaluate"))
        .collect()
}

/// Sync evaluation core shared by the hook-free path and `evaluate_async`'s
/// pre-hook computation.
fn evaluate_core(
    base: &[PermissionRule],
    saved: &[PermissionRule],
    statements: &[PolicyStatement],
    action: &str,
    resources: &[String],
    save: Option<&[String]>,
    opaque_reason: Option<&str>,
    _hook: Option<()>,
) -> Evaluation {
    if evaluate_rules_all(base, action, resources) == PermissionEffect::Deny {
        return Evaluation {
            effect: PermissionEffect::Deny,
            message: None,
            required: false,
            save: save.map(ToOwned::to_owned),
        };
    }
    let decision = tool_policy(statements, action, resources, opaque_reason);
    if let Some(PolicyDecision::Deny { message }) = &decision {
        return Evaluation {
            effect: PermissionEffect::Deny,
            message: Some(message.clone()),
            required: false,
            save: save.map(ToOwned::to_owned),
        };
    }
    let save_denied = policy_save_denied(statements, action, resources, save);
    let effect = if save_denied {
        evaluate_rules_all(base, action, resources)
    } else {
        evaluate_all(base, saved, action, resources)
    };
    if matches!(decision, Some(PolicyDecision::Ask)) {
        // TS returns `{effect: "ask", required: true}` with no `save`: a
        // policy-forced ask never offers "always".
        return Evaluation { effect: PermissionEffect::Ask, message: None, required: true, save: None };
    }
    Evaluation {
        effect,
        message: None,
        required: false,
        save: if save_denied { None } else { save.map(ToOwned::to_owned) },
    }
}

/// `evaluateAll` over configured rules only (TS `evaluateAll(base, ...)`,
/// deny if any resource denies; ask if any asks).
fn evaluate_rules_all(base: &[PermissionRule], action: &str, resources: &[String]) -> PermissionEffect {
    let mut any_ask = false;
    for resource in resources {
        match evaluate_rules(base, action, resource).unwrap_or(PermissionEffect::Ask) {
            PermissionEffect::Deny => return PermissionEffect::Deny,
            PermissionEffect::Ask => any_ask = true,
            _ => {}
        }
    }
    if any_ask { PermissionEffect::Ask } else { PermissionEffect::Allow }
}

/// Whether an unattended caller may proceed for a forced policy ask or an
/// unresolved ask: TS settles both through the unattended ruleset
/// (`override` when the pre-hook effect was ask, else the unattended rules
/// alone); the preview only carries the creation/run-time subsets, so this
/// mirrors those callers directly.

/// TS `ShellPermissions` opaque branch (portable scanner, `shell/scan.ts`
/// `Result.opaque`): reason strings are the scanner's `OpaqueReason`
/// literals. This is the reachable subset of that scanner for the preview
/// shell gate: commands it cannot analyze get the two TS requests
/// (`external_directory` on `*`, `shell` on the exact command with
/// `metadata.reason`, never saved). Full Bash/Zsh/PowerShell grammar
/// parity is a recorded limit; the dynamic-execution sinks and the
/// structural failures below are the ones TS tests pin.
pub(super) fn shell_opaque_reason(command: &str) -> Option<&'static str> {
    const MAX_INPUT_LENGTH: usize = 64 * 1024;
    if command.len() > MAX_INPUT_LENGTH {
        return Some("invalid-structure");
    }
    // Trailing backslash with nothing after it (`unterminated-escape`, scan.ts:565).
    {
        let mut escaped = false;
        let mut last_escape_at_end = false;
        for ch in command.chars() {
            if escaped {
                escaped = false;
                last_escape_at_end = false;
            } else if ch == '\\' {
                escaped = true;
                last_escape_at_end = true;
            } else {
                last_escape_at_end = false;
            }
        }
        if last_escape_at_end {
            return Some("unterminated-escape");
        }
    }
    // Unterminated quote (single, double, or ANSI-C $'...'), respecting escapes.
    {
        let bytes: Vec<char> = command.chars().collect();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                '\'' => {
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == '\'' {
                            closed = true;
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    if !closed {
                        return Some("unterminated-quote");
                    }
                }
                '"' => {
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        match bytes[i] {
                            '\\' => i += 2,
                            '"' => {
                                closed = true;
                                i += 1;
                                break;
                            }
                            _ => i += 1,
                        }
                    }
                    if !closed {
                        return Some("unterminated-quote");
                    }
                }
                '$' if i + 1 < bytes.len() && bytes[i + 1] == '\'' => {
                    i += 2;
                    let mut closed = false;
                    while i < bytes.len() {
                        match bytes[i] {
                            '\\' => i += 2,
                            '\'' => {
                                closed = true;
                                i += 1;
                                break;
                            }
                            _ => i += 1,
                        }
                    }
                    if !closed {
                        return Some("unterminated-quote");
                    }
                }
                _ => i += 1,
            }
        }
    }
    // Heredoc operator without an unquoted terminator word on the same line
    // (`<<` / `<<-`): TS scan.ts heredoc branch.
    if command.split('\n').any(|line| {
        let mut search = line;
        loop {
            match search.find("<<") {
                None => return false,
                Some(at) => {
                    let after = &search[at + 2..];
                    let after = after.strip_prefix('-').unwrap_or(after).trim_start();
                    let word: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    if word.is_empty() {
                        return true;
                    }
                    search = &search[at + 2..];
                }
            }
        }
    }) {
        return Some("heredoc");
    }
    // Command/process substitution or backticks outside single quotes, and
    // unclosed substitution spans (`command-substitution` when the close is a
    // `)`, TS scan.ts close handling).
    {
        let bytes: Vec<char> = command.chars().collect();
        let mut i = 0;
        let mut in_single = false;
        let mut in_double = false;
        while i < bytes.len() {
            let ch = bytes[i];
            match ch {
                '\\' if !in_single => {
                    i += 2;
                    continue;
                }
                '\'' if !in_double => {
                    in_single = !in_single;
                }
                '"' if !in_single => {
                    in_double = !in_double;
                }
                '`' if !in_single => {
                    return Some("command-substitution");
                }
                '$' if !in_single && i + 1 < bytes.len() && bytes[i + 1] == '(' => {
                    // Arithmetic $((...)) is analyzable in TS; plain $(...)
                    // with an unclosed span is opaque command-substitution.
                    if i + 2 < bytes.len() && bytes[i + 2] == '(' {
                        i += 3;
                        continue;
                    }
                    let mut depth = 1usize;
                    let mut j = i + 2;
                    let mut closed = false;
                    while j < bytes.len() {
                        match bytes[j] {
                            '\\' => j += 1,
                            '(' => depth += 1,
                            ')' => {
                                depth -= 1;
                                if depth == 0 {
                                    closed = true;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    if !closed {
                        return Some("command-substitution");
                    }
                    i = j;
                }
                _ => {}
            }
            i += 1;
        }
        if in_single || in_double {
            return Some("unterminated-quote");
        }
    }
    // Dynamic-execution sinks (scan.ts finishBashCommand): `eval`, alias
    // definitions (`alias x=...`, Dash expands them in-script), `set -k` /
    // `set ... keyword`, and compgen -C/-F.
    for stmt in command.split(|c| c == ';' || c == '\n' || c == '&' || c == '|') {
        let mut words = stmt.split_whitespace();
        let first = words.next().unwrap_or("");
        let first = first.strip_prefix('(').unwrap_or(first);
        match first {
            "eval" => return Some("dynamic-execution"),
            "alias" => {
                if words.any(|w| w.contains('=')) {
                    return Some("dynamic-execution");
                }
            }
            "set" => {
                if words.any(|w| (w.starts_with('-') && w[1..].contains('k')) || w == "keyword") {
                    return Some("dynamic-execution");
                }
            }
            "compgen" => {
                if words.any(|w| w.starts_with('-') && (w.contains('C') || w.contains('F'))) {
                    return Some("dynamic-execution");
                }
            }
            _ => {}
        }
    }
    // Compound structures the scanner rejects wholesale (scan.ts
    // `compound-command`): leading `if/for/while/until/select/case`, group
    // `{ ...; }`, and subshell `( ... )` at command start.
    {
        let trimmed = command.trim_start();
        let head: String = trimmed.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if matches!(head.as_str(), "if" | "for" | "while" | "until" | "select" | "case" | "function")
            || trimmed.starts_with('{')
            || trimmed.starts_with('(')
        {
            return Some("compound-command");
        }
    }
    None
}

/// TS `ShellPermissions.UnverifiableError.message`.
pub(super) fn shell_unverifiable_message(reason: &str) -> String {
    format!(
        "Portable shell scanner cannot analyze command: {reason}. A shell deny rule is configured and the command cannot be checked against it; rewrite it without eval or other dynamic execution."
    )
}

pub(super) fn unattended_message(action: &str) -> String {
    format!("Permission {action} needs approval, and nobody is present to give it")
}

/// TS `Permission.ask`: evaluate against the session/agent/config policy with
/// saved approvals as fallback; register a pending request on `ask`.
pub(super) async fn ask_pre_hook(
    session_id: &str,
    input: &AskInput,
    store: &Store,
    config: &serde_json::Value,
    root: &str,
    bus: &EventBus,
) -> error::Result<Result<(String, PermissionEffect, Option<String>), (StatusCode, Bytes)>> {
    // Hook-free core: the bridge fires `evaluate` in-session after this
    // returns, so Rust must not re-enter the (busy) JS session here.
    let session = match store.get(session_id).await? {
        Some(session) => session,
        None => return Ok(Err(missing_session_reply(session_id)?)),
    };
    let agent_id = input.agent.clone().flatten().or_else(|| session.agent.clone().map(|agent| agent.0));
    let base = super::runner::ruleset_for(config, agent_id.as_deref().unwrap_or(""), session.permissions.as_ref());
    super::startup::resolve_and_persist_best_effort(store, root).await;
    let project_id = super::location::resolve_project(root).await.map_err(error::Error::from)?.id.0;
    let saved_rows = store.permission_saved_list(&project_id).await?;
    let saved: Vec<PermissionRule> = saved_rows
        .iter()
        .map(|item| PermissionRule {
            action: item.action.clone(),
            resource: item.resource.clone(),
            effect: PermissionEffect::Allow,
        })
        .collect();
    let id = input.id.clone().flatten().unwrap_or_else(|| format!("per_{}", opencode_api::id::ascending()));
    let statements = statements_for(root).await;
    let opaque_reason =
        input.metadata.as_ref().and_then(|metadata| metadata.get("reason")).and_then(serde_json::Value::as_str);
    let evaluation =
        evaluate(&base, &saved, &statements, &input.action, &input.resources, input.save.as_deref(), opaque_reason);
    Ok(Ok((id, evaluation.effect, evaluation.message)))
}

/// TS `Permission.ask`: evaluate (with `permission.evaluate` hooks) and
/// maybe register a pending request. Wrapper over `ask_inner` with no
/// preset event.
pub(super) async fn ask(
    session_id: &str,
    input: &AskInput,
    store: &Store,
    config: &serde_json::Value,
    root: &str,
    bus: &EventBus,
) -> error::Result<Result<(String, PermissionEffect, Option<String>), (StatusCode, Bytes)>> {
    ask_inner(session_id, input, store, config, root, bus, None).await
}

/// `ask` with an already-fired `permission.evaluate` event (bridge
/// in-session dispatch): `effect`/`message` are the mutated values the
/// plugins produced; Rust only registers the pending request on ask.
pub(super) async fn ask_with_event(
    session_id: &str,
    input: &AskInput,
    effect: PermissionEffect,
    message: Option<String>,
    required: bool,
    store: &Store,
    root: &str,
    bus: &EventBus,
) -> error::Result<Result<(String, PermissionEffect, Option<String>), (StatusCode, Bytes)>> {
    ask_inner(session_id, input, store, &serde_json::Value::Null, root, bus, Some((effect, message, required))).await
}

async fn ask_inner(
    session_id: &str,
    input: &AskInput,
    store: &Store,
    config: &serde_json::Value,
    root: &str,
    bus: &EventBus,
    preset: Option<(PermissionEffect, Option<String>, bool)>,
) -> error::Result<Result<(String, PermissionEffect, Option<String>), (StatusCode, Bytes)>> {
    let session = match store.get(session_id).await? {
        Some(session) => session,
        None => return Ok(Err(missing_session_reply(session_id)?)),
    };
    let agent_id = input.agent.clone().flatten().or_else(|| session.agent.clone().map(|agent| agent.0));
    let base = super::runner::ruleset_for(config, agent_id.as_deref().unwrap_or(""), session.permissions.as_ref());
    super::startup::resolve_and_persist_best_effort(store, root).await;
    let project_id = super::location::resolve_project(root).await.map_err(error::Error::from)?.id.0;
    let saved_rows = store.permission_saved_list(&project_id).await?;
    let saved: Vec<PermissionRule> = saved_rows
        .iter()
        .map(|item| PermissionRule {
            action: item.action.clone(),
            resource: item.resource.clone(),
            effect: PermissionEffect::Allow,
        })
        .collect();
    let id = input.id.clone().flatten().unwrap_or_else(|| format!("per_{}", opencode_api::id::ascending()));
    let statements = statements_for(root).await;
    let opaque_reason =
        input.metadata.as_ref().and_then(|metadata| metadata.get("reason")).and_then(serde_json::Value::as_str);
    let evaluation = match &preset {
        Some((effect, message, required)) => Evaluation {
            effect: effect.clone(),
            message: message.clone(),
            required: *required,
            save: input.save.clone(),
        },
        None => {
            evaluate_async(
                &base,
                &saved,
                &statements,
                &EvaluateInput {
                    session_id: session_id.to_owned(),
                    agent: agent_id.clone(),
                    action: input.action.clone(),
                    resources: input.resources.clone(),
                    save: input.save.clone(),
                    metadata: clean_metadata(input.metadata.as_ref()),
                    source: input.source.clone(),
                },
                opaque_reason,
                root,
                None,
            )
            .await
        }
    };
    let effect = evaluation.effect.clone();
    if effect == PermissionEffect::Ask {
        {
            let map = pending().lock().await;
            if map.contains_key(&id) {
                return Ok(Err(json(
                    StatusCode::CONFLICT,
                    ConflictError {
                        tag: ConflictError::TAG.into(),
                        message: format!("Permission request already pending: {id}"),
                        resource: Some(id.clone()),
                    },
                )?));
            }
        }
        let mut metadata = clean_metadata(input.metadata.as_ref());
        if evaluation.required {
            metadata.get_or_insert_default().insert("required".into(), serde_json::json!(true));
        }
        let request = PermissionRequest {
            id: id.clone().into(),
            session_id: SessionID::from(session_id.to_owned()),
            action: input.action.clone(),
            resources: input.resources.clone(),
            save: evaluation.save.clone(),
            metadata,
            source: input.source.clone(),
            message: evaluation.message.clone(),
        };
        let item = Pending {
            request: request.clone(),
            settled: Arc::new(Notify::new()),
            decision: Arc::new(Mutex::new(None)),
        };
        pending().lock().await.insert(id.clone(), item);
        super::event_bus::publish_permission_asked(bus, &request);
    }
    Ok(Ok((id, effect, evaluation.message.clone())))
}

/// Registers a pending interactive ask and publishes `permission.asked`
/// (used by the runner's tool gate; `ask` above does the same for HTTP).
pub(super) async fn register_ask(request: &PermissionRequest) -> Result<(), String> {
    let id = request.id.0.clone();
    {
        let map = pending().lock().await;
        if map.contains_key(&id) {
            return Err(format!("Permission request already pending: {id}"));
        }
    }
    let item =
        Pending { request: request.clone(), settled: Arc::new(Notify::new()), decision: Arc::new(Mutex::new(None)) };
    pending().lock().await.insert(id, item);
    Ok(())
}

/// Waits for a pending request to be replied to (TS `Permission` deferred):
/// returns the recorded decision, or `None` on timeout/interrupt. The runner
/// uses this for tool-call asks (interactive approval) instead of failing.
pub(super) async fn await_decision(
    request_id: &str,
    interrupted: &mut tokio::sync::watch::Receiver<bool>,
) -> Option<String> {
    await_decision_inner(request_id, Some(interrupted)).await
}

/// Wait for a registered request outside any drain (plugin host
/// `permission.assert` from a command): the pending item is the source of
/// truth, so a reply that already landed is never lost.
pub(super) async fn await_decision_standalone(request_id: &str) -> Option<String> {
    await_decision_inner(request_id, None).await
}

async fn await_decision_inner(
    request_id: &str,
    mut interrupted: Option<&mut tokio::sync::watch::Receiver<bool>>,
) -> Option<String> {
    let item = pending().lock().await.get(request_id).cloned()?;
    loop {
        if let Some(decision) = item.decision.lock().await.clone() {
            pending().lock().await.shift_remove(request_id);
            return Some(decision);
        }
        if interrupted.as_deref().is_some_and(|watch| *watch.borrow()) {
            return None;
        }
        // Wait without tokio timers: this future also runs on the plugin
        // driver's cooperative poll (`Returned::Block`), where
        // `tokio::time` never fires. A short poll cadence plus the pinned
        // notification covers both runtimes; the decision cell is the
        // source of truth, so a reply that already landed is never lost.
        let notified = item.settled.notified();
        tokio::pin!(notified);
        tokio::select! {
            _ = &mut notified => {}
            changed = async {
                match interrupted.as_deref_mut() {
                    Some(watch) => watch.changed().await,
                    None => std::future::pending::<Result<(), tokio::sync::watch::error::RecvError>>().await,
                }
            } => {
                if changed.is_err() || interrupted.as_deref().is_some_and(|watch| *watch.borrow()) {
                    return None;
                }
            }
            _ = sleep_poll() => {}
        }
    }
}

/// Cooperative poll beat usable outside a tokio runtime (the plugin
/// driver's `Block` poll): yields Pending a bounded number of times with
/// the caller's waker re-registered by the pinned notification, then
/// resolves so the retained decision is re-read.
fn sleep_poll() -> PollBeat {
    PollBeat { left: 50 }
}

struct PollBeat {
    left: u32,
}

impl std::future::Future for PollBeat {
    type Output = ();
    fn poll(mut self: std::pin::Pin<&mut Self>, _cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        if self.left == 0 {
            return std::task::Poll::Ready(());
        }
        self.left -= 1;
        std::task::Poll::Pending
    }
}

pub(super) async fn list_all() -> Vec<PermissionRequest> {
    pending().lock().await.values().map(|item| item.request.clone()).collect()
}

pub(super) async fn list_for_session(session_id: &str) -> Vec<PermissionRequest> {
    pending()
        .lock()
        .await
        .values()
        .filter(|item| item.request.session_id.0 == session_id)
        .map(|item| item.request.clone())
        .collect()
}

pub(super) async fn get_owned(session_id: &str, request_id: &str) -> Option<PermissionRequest> {
    pending()
        .lock()
        .await
        .get(request_id)
        .filter(|item| item.request.session_id.0 == session_id)
        .map(|item| item.request.clone())
}

/// TS `Permission.reply`: publish, settle the request (and same-message
/// siblings on reject / newly allowed ones on always), save approvals.
pub(super) async fn reply(
    session_id: &str,
    request_id: &str,
    decision: &str,
    store: &Store,
    config: &serde_json::Value,
    root: &str,
    bus: &EventBus,
) -> error::Result<Option<(StatusCode, Bytes)>> {
    let existing = {
        let map = pending().lock().await;
        match map.get(request_id).filter(|item| item.request.session_id.0 == session_id) {
            Some(item) => item.clone(),
            None => return Ok(Some(missing_request(request_id)?)),
        }
    };
    super::event_bus::publish_permission_replied(bus, session_id, request_id, decision);
    if decision == "reject" {
        let message_id = existing.request.source.as_ref().map(|source| source.message_id.clone());
        *existing.decision.lock().await = Some("reject".into());
        existing.settled.notify_waiters();
        {
            let mut map = pending().lock().await;
            if let Some(message_id) = &message_id {
                let siblings: Vec<String> = map
                    .iter()
                    .filter(|(_, item)| {
                        item.request.session_id.0 == session_id
                            && item.request.source.as_ref().is_some_and(|source| &source.message_id == message_id)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                for sibling in siblings {
                    super::event_bus::publish_permission_replied(bus, session_id, &sibling, "reject");
                    if let Some(item) = map.shift_remove(&sibling) {
                        *item.decision.lock().await = Some("reject".into());
                        item.settled.notify_waiters();
                    }
                }
            }
        }
        return Ok(None);
    }
    if decision == "always"
        && let Some(save) = &existing.request.save
        && !save.is_empty()
    {
        super::startup::resolve_and_persist_best_effort(store, root).await;
        let project = super::location::resolve_project(root).await.map_err(error::Error::from)?;
        store.permission_saved_add(&project.id.0, &existing.request.action, save).await?;
    }
    *existing.decision.lock().await = Some(decision.to_owned());
    existing.settled.notify_waiters();
    // The registry entry stays until `await_decision` picks the outcome up
    // (TS removes it in `assert` cleanup after the deferred settles).
    if decision == "always" && existing.request.save.as_ref().is_some_and(|save| !save.is_empty()) {
        // Settle siblings the new saved approvals now allow (TS re-evaluates).
        let project_id = super::location::resolve_project(root).await.map_err(error::Error::from)?.id.0;
        let saved_rows = store.permission_saved_list(&project_id).await?;
        let saved: Vec<PermissionRule> = saved_rows
            .iter()
            .map(|item| PermissionRule {
                action: item.action.clone(),
                resource: item.resource.clone(),
                effect: PermissionEffect::Allow,
            })
            .collect();
        let session = store.get(session_id).await?;
        let candidates: Vec<(String, PermissionRequest)> = {
            let map = pending().lock().await;
            map.iter()
                .filter(|(_, item)| {
                    !item
                        .request
                        .metadata
                        .as_ref()
                        .is_some_and(|metadata| metadata.get("required") == Some(&serde_json::json!(true)))
                })
                .map(|(id, item)| (id.clone(), item.request.clone()))
                .collect()
        };
        for (sibling_id, request) in candidates {
            let agent = session.as_ref().and_then(|session| session.agent.clone()).map(|agent| agent.0);
            let base = super::runner::ruleset_for(
                config,
                agent.as_deref().unwrap_or(""),
                session.as_ref().and_then(|s| s.permissions.clone()).as_ref(),
            );
            if evaluate_all(&base, &saved, &request.action, &request.resources) == PermissionEffect::Allow {
                super::event_bus::publish_permission_replied(bus, &request.session_id.0, &sibling_id, "always");
                let mut map = pending().lock().await;
                if let Some(item) = map.shift_remove(&sibling_id) {
                    *item.decision.lock().await = Some("always".into());
                    item.settled.notify_waiters();
                }
            }
        }
    }
    Ok(None)
}

/// Settle every pending request of a deleted session (TS settlement on delete).
pub(super) async fn settle_session(session_id: &str, bus: &EventBus) {
    let items: Vec<(String, Pending)> = {
        let mut map = pending().lock().await;
        let ids: Vec<String> =
            map.iter().filter(|(_, item)| item.request.session_id.0 == session_id).map(|(id, _)| id.clone()).collect();
        ids.iter().filter_map(|id| map.shift_remove(id).map(|item| (id.clone(), item))).collect()
    };
    for (id, item) in items {
        super::event_bus::publish_permission_replied(bus, session_id, &id, "reject");
        *item.decision.lock().await = Some("reject".into());
        item.settled.notify_waiters();
    }
}

pub(super) fn saved_not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        PermissionSavedNotFoundError {
            tag: PermissionSavedNotFoundError::TAG.into(),
            id: id.to_owned(),
            message: format!("Saved permission not found: {id}"),
        },
    )
}

pub(super) fn saved_conflict(action: &str, resource: &str, id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::CONFLICT,
        ConflictError {
            tag: ConflictError::TAG.into(),
            message: format!("A saved permission already allows {action} for {resource}"),
            resource: Some(id.to_owned()),
        },
    )
}

#[cfg(test)]
mod wildcard_tests {
    use super::wildcard_match;
    #[test]
    fn wildcard_trailing_space_star_matches_bare_prefix() {
        assert!(wildcard_match("git status", "git status *"), "bare prefix");
        assert!(wildcard_match("git status --short", "git status *"), "with args");
        assert!(!wildcard_match("git stash", "git status *"), "different verb");
    }
}
