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
    if let Some(stripped) = regex.strip_suffix(&regex::escape(" .*")) {
        regex = format!("{stripped}( .*)?");
    }
    regex.push('$');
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

/// Evaluate one action/resources pair for automation creation authorization.
pub(super) fn evaluate_for_automation(
    base: &[PermissionRule],
    saved: &[PermissionRule],
    action: &str,
    resources: &[String],
) -> PermissionEffect {
    evaluate_all(base, saved, action, resources)
}

/// TS `Permission.ask`: evaluate against the session/agent/config policy with
/// saved approvals as fallback; register a pending request on `ask`.
pub(super) async fn ask(
    session_id: &str,
    input: &AskInput,
    store: &Store,
    config: &serde_json::Value,
    root: &str,
    bus: &EventBus,
) -> error::Result<Result<(String, PermissionEffect), (StatusCode, Bytes)>> {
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
    let effect = evaluate_all(&base, &saved, &input.action, &input.resources);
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
        let request = PermissionRequest {
            id: id.clone().into(),
            session_id: SessionID::from(session_id.to_owned()),
            action: input.action.clone(),
            resources: input.resources.clone(),
            save: input.save.clone(),
            metadata: clean_metadata(input.metadata.as_ref()),
            source: input.source.clone(),
            message: None,
        };
        let item = Pending {
            request: request.clone(),
            settled: Arc::new(Notify::new()),
            decision: Arc::new(Mutex::new(None)),
        };
        pending().lock().await.insert(id.clone(), item);
        super::event_bus::publish_permission_asked(bus, &request);
    }
    Ok(Ok((id, effect)))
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
    let item = pending().lock().await.get(request_id).cloned()?;
    loop {
        if *interrupted.borrow() {
            return None;
        }
        if let Some(decision) = item.decision.lock().await.clone() {
            return Some(decision);
        }
        tokio::select! {
            _ = item.settled.notified() => {}
            changed = interrupted.changed() => {
                if changed.is_err() || *interrupted.borrow() {
                    return None;
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {
                // Long asks stay open; loop re-checks interrupt/decision.
            }
        }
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
        {
            let mut map = pending().lock().await;
            map.shift_remove(request_id);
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
        *existing.decision.lock().await = Some("reject".into());
        existing.settled.notify_waiters();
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
    {
        let mut map = pending().lock().await;
        map.shift_remove(request_id);
    }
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
