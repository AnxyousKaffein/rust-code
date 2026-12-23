//! Automations (`Automation` service subset): durable CRUD over the preview
//! store with TS create/update validation basics (session existence, prompt
//! target, duration strings, `name` required). A background tick fires due
//! timer automations (TS `Automation.tick` subset: skip missed slots instead
//! of bursting); manual `run` executes immediately.

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    AutomationAction, AutomationActionCode, AutomationActionInput, AutomationActionPrompt, AutomationActionShell,
    AutomationInfo, AutomationNotFoundError, AutomationStatus, AutomationTarget, AutomationTrigger, BlobImageTime,
    ForbiddenError, InvalidRequestError, PermissionEffect, SessionInfo, SessionNotFoundError, TaggedError,
};
use opencode_util::error;
use serde::Deserialize;
use serde_json::Value;

use super::json;
use super::session_store::Store;

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        AutomationNotFoundError {
            tag: AutomationNotFoundError::TAG.into(),
            automation_id: id.to_owned(),
            message: format!("Automation not found: {id}"),
        },
    )
}

fn invalid(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message,
            kind: Some("automation".into()),
            field: None,
        },
    )
}

fn forbidden(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(StatusCode::FORBIDDEN, ForbiddenError { tag: ForbiddenError::TAG.into(), message })
}

/// TS `AutomationCode.authorize` HTTP subset: with `Permission.Unattended = []`
/// a stateless caller has no UI to approve an `ask`, so deny fails fast and an
/// unresolved ask becomes the exact ForbiddenError TS surfaces.
async fn authorize_code_creation(
    code: &AutomationActionCode,
    owner: Option<&SessionInfo>,
    config: &Value,
    store: &Store,
) -> error::Result<Option<(StatusCode, Bytes)>> {
    let Some(owner) = owner else {
        return Ok(Some(invalid("A code action needs a session".into())?));
    };
    let scanned = super::automation_code::scan_tools(&code.code);
    if let Err(reason) = super::automation_code::resolve_tools(&scanned) {
        return Ok(Some(invalid(reason)?));
    }
    let agent = owner.agent.as_ref().map(|agent| agent.0.as_str()).unwrap_or("build");
    let base = super::runner::ruleset_for(config, agent, owner.permissions.as_ref());
    let root = owner.location.directory.0.as_str();
    super::startup::resolve_and_persist_best_effort(store, root).await;
    let project_id = super::location::resolve_project(root).await.map_err(error::Error::from)?.id.0;
    let saved_rows = store.permission_saved_list(&project_id).await?;
    let saved: Vec<_> = saved_rows
        .iter()
        .map(|item| opencode_api_types::PermissionRule {
            action: item.action.clone(),
            resource: item.resource.clone(),
            effect: PermissionEffect::Allow,
        })
        .collect();
    let statements = super::permission::statements_for(root).await;
    let mut actions: Vec<String> = vec!["execute".into()];
    for path in &scanned {
        if !actions.iter().any(|action| action == path) {
            actions.push(path.clone());
        }
    }
    for action in &actions {
        // TS `request(item)`: `"*"` plus every scoped `ask` resource for the action.
        let mut resources: Vec<String> = vec!["*".to_owned()];
        for rule in base.iter().chain(owner.permissions.as_ref().into_iter().flatten()) {
            if rule.action == *action
                && rule.effect == PermissionEffect::Ask
                && !resources.iter().any(|resource| resource == &rule.resource)
            {
                resources.push(rule.resource.clone());
            }
        }
        // TS `AutomationCode.authorize` runs under `Permission.Unattended = []`:
        // a configured or `tool.use` deny fails fast (policy message when
        // ManagedPolicy denies), and a forced policy ask or an unresolved ask
        // becomes the exact unattended denial.
        let evaluation = super::permission::evaluate_async(
            &base,
            &saved,
            &statements,
            &super::permission::EvaluateInput {
                session_id: owner.id.0.clone(),
                agent: Some(agent.to_owned()),
                action: action.clone(),
                resources: resources.clone(),
                save: None,
                metadata: None,
                source: None,
            },
            None,
            root,
            Some(&[]),
        )
        .await;
        match evaluation.effect {
            PermissionEffect::Deny => {
                let message = evaluation.message.unwrap_or_else(|| format!("Permission denied: {action}"));
                return Ok(Some(forbidden(message)?));
            }
            PermissionEffect::Ask => {
                return Ok(Some(forbidden(super::permission::unattended_message(action))?));
            }
            PermissionEffect::Allow | PermissionEffect::Unknown(_) => {}
        }
    }
    Ok(None)
}

fn missing_session(session_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        SessionNotFoundError {
            tag: SessionNotFoundError::TAG.into(),
            session_id: session_id.to_owned(),
            message: format!("Session not found: {session_id}"),
        },
    )
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

/// Duration strings like "90 seconds" / "5 minutes" / "2 hours" (TS `durationMillis` subset).
fn duration_millis(value: &str) -> Option<f64> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    let amount: f64 = parts[0].parse().ok()?;
    let unit = parts[1].to_lowercase();
    let factor = match unit.as_str() {
        "millisecond" | "milliseconds" | "ms" => 1.0,
        "second" | "seconds" | "sec" | "secs" | "s" => 1_000.0,
        "minute" | "minutes" | "min" | "mins" | "m" => 60_000.0,
        "hour" | "hours" | "hr" | "hrs" | "h" => 3_600_000.0,
        "day" | "days" | "d" => 86_400_000.0,
        _ => return None,
    };
    Some(amount * factor)
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

#[derive(Deserialize)]
struct CreateInput {
    #[serde(default, deserialize_with = "present", rename = "sessionID")]
    #[allow(non_snake_case)]
    sessionID: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    directory: Option<Option<String>>,
    name: String,
    trigger: AutomationTrigger,
    action: AutomationActionInput,
    #[serde(default, deserialize_with = "present")]
    expires: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    timeout: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    state: Option<Option<serde_json::Value>>,
}

fn validate_trigger(trigger: &AutomationTrigger) -> Option<String> {
    match trigger {
        AutomationTrigger::Every(every) => {
            let text = every.every.0.clone();
            match duration_millis(&text) {
                None => Some(format!("Invalid duration: {text}")),
                Some(ms) if ms <= 0.0 => Some(format!("Duration must be positive: {text}")),
                _ => None,
            }
        }
        AutomationTrigger::At(at) => {
            let text = at.at.clone();
            if text.trim().is_empty() { Some("Invalid time".into()) } else { None }
        }
        AutomationTrigger::Cron(cron) => {
            if cron.cron.trim().is_empty() {
                Some("Invalid cron expression".into())
            } else {
                None
            }
        }
        AutomationTrigger::Event(_) => None,
        AutomationTrigger::Unknown(_) => Some("Unknown trigger type".into()),
    }
}

/// TS `firstDue` interval floor: code actions may run every 15s; prompt and
/// shell automations need at least one minute.
fn validate_every_minimum(trigger: &AutomationTrigger, action: &AutomationAction) -> Option<String> {
    let AutomationTrigger::Every(every) = trigger else { return None };
    let text = &every.every.0;
    let ms = duration_millis(text)?;
    let (minimum, reason) = if matches!(action, AutomationAction::Code(_)) {
        (15_000.0, "every must be at least 15 seconds")
    } else {
        (60_000.0, "every must be at least 1 minute")
    };
    (ms < minimum).then(|| reason.to_owned())
}

/// TS `AutomationEvent.check`: an `Event` trigger fails unless the MCP server
/// is connected, offers the type, and accepts push delivery for these args.
async fn validate_event_trigger(trigger: &AutomationTrigger) -> Option<String> {
    let AutomationTrigger::Event(event) = trigger else { return None };
    let types = match super::mcp::event_types(&event.server).await {
        Ok(types) => types,
        Err(message) => return Some(message),
    };
    let found =
        types.iter().find(|item| item.get("name").and_then(serde_json::Value::as_str) == Some(event.event.as_str()));
    let Some(found) = found else {
        return Some(format!("No push event type {} on MCP server {}", event.event, event.server));
    };
    let push = found
        .get("delivery")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|delivery| delivery.iter().any(|item| item.as_str() == Some("push")));
    if !push {
        return Some(format!("No push event type {} on MCP server {}", event.event, event.server));
    }
    None
}

fn action_from_input(input: &AutomationActionInput, default_session: Option<&str>) -> Result<AutomationAction, String> {
    match input {
        AutomationActionInput::Prompt(prompt) => {
            if prompt.prompt.trim().is_empty() {
                return Err("Prompt must not be empty".into());
            }
            let to = match &prompt.to {
                Some(AutomationTarget::Object(target)) => AutomationTarget::Object(target.clone()),
                Some(AutomationTarget::Object2(target)) => AutomationTarget::Object2(target.clone()),
                Some(AutomationTarget::Unknown(value)) => AutomationTarget::Unknown(value.clone()),
                None => match default_session {
                    Some(session) => {
                        AutomationTarget::Object(opencode_api_types::AutomationTargetObject { session: session.into() })
                    }
                    None => AutomationTarget::Object(opencode_api_types::AutomationTargetObject { session: "".into() }),
                },
            };
            Ok(AutomationAction::Prompt(AutomationActionPrompt {
                r#type: Default::default(),
                prompt: prompt.prompt.clone(),
                to,
            }))
        }
        AutomationActionInput::Code(code) => Ok(AutomationAction::Code(AutomationActionCode {
            r#type: Default::default(),
            code: code.code.clone(),
            args: code.args.clone(),
        })),
        AutomationActionInput::Shell(shell) => Ok(AutomationAction::Shell(AutomationActionShell {
            r#type: Default::default(),
            command: shell.command.clone(),
        })),
        AutomationActionInput::Unknown(value) => Ok(AutomationAction::Unknown(value.clone())),
    }
}

fn next_due(trigger: &AutomationTrigger, now: f64) -> Option<f64> {
    match trigger {
        AutomationTrigger::Every(every) => {
            let text = &every.every.0;
            duration_millis(text).map(|ms| now + ms)
        }
        AutomationTrigger::At(at) => {
            let text = &at.at;
            parse_instant(text, now)
        }
        _ => None,
    }
}

fn parse_instant(text: &str, now: f64) -> Option<f64> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("in ") {
        return duration_millis(rest).map(|ms| now + ms);
    }
    // ISO timestamps parse via chrono-free fallback: only epoch-ms is exact here.
    trimmed.parse::<f64>().ok()
}

fn tz_of(trigger: &AutomationTrigger) -> String {
    trigger.tz().map(ToOwned::to_owned).unwrap_or_else(|| "UTC".into())
}

/// `POST /api/experimental/automation`
pub(super) async fn create(body: Incoming, store: &Store, config: &Value) -> error::Result<(StatusCode, Bytes)> {
    let input: CreateInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: reason,
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match create_typed(&input, store, config).await? {
        Ok(info) => json(StatusCode::OK, serde_json::json!({ "data": info })),
        Err(reply) => Ok(reply),
    }
}

/// Typed creation core shared by the HTTP route and the plugin host
/// (`experimental.automation.create`). Non-creation failures already
/// carry their HTTP reply; transport errors ride `error::Result`.
async fn create_typed(
    input: &CreateInput,
    store: &Store,
    config: &Value,
) -> error::Result<Result<AutomationInfo, (StatusCode, Bytes)>> {
    if input.name.trim().is_empty() {
        return invalid("Name must not be empty".into()).map(Result::Err);
    }
    if let Some(reason) = validate_trigger(&input.trigger) {
        return invalid(reason).map(Result::Err);
    }
    if let Some(reason) = validate_event_trigger(&input.trigger).await {
        return invalid(reason).map(Result::Err);
    }
    let session_id = input.sessionID.clone().flatten();
    let (directory, project_id) = match &session_id {
        Some(id) => match store.get(id).await? {
            Some(session) => (session.location.directory.0.clone(), session.project_id.0.clone()),
            None => return missing_session(id).map(Result::Err),
        },
        None => {
            let directory = input.directory.clone().flatten().unwrap_or_default();
            (directory, String::new())
        }
    };
    let action = match action_from_input(&input.action, session_id.as_deref()) {
        Ok(action) => action,
        Err(reason) => return invalid(reason).map(Result::Err),
    };
    if let Some(reason) = validate_every_minimum(&input.trigger, &action) {
        return invalid(reason).map(Result::Err);
    }
    // Prompt actions targeting an explicit session must resolve it.
    if let AutomationAction::Prompt(prompt) = &action
        && let AutomationTarget::Object(target) = &prompt.to
        && !target.session.0.is_empty()
        && store.get(&target.session.0).await?.is_none()
    {
        return invalid(format!("Target session {} was not found", target.session.0)).map(Result::Err);
    }
    if let AutomationAction::Code(code_action) = &action {
        let owner = match &session_id {
            Some(id) => store.get(id).await?,
            None => None,
        };
        if let Some(reply) = authorize_code_creation(code_action, owner.as_ref(), config, store).await? {
            return Ok(Result::Err(reply));
        }
    }
    let now = opencode_util::time::now_ms() as f64;
    let expires = match (&input.expires, &session_id) {
        (Some(Some(text)), _) => parse_instant(text, now),
        _ => None,
    };
    let _ = expires;
    let timeout = input
        .timeout
        .clone()
        .flatten()
        .and_then(|text| duration_millis(&text).map(|_| opencode_api_types::AutomationDuration(text.clone())));
    let info = AutomationInfo {
        id: format!("aut_{}", opencode_api::id::ascending()).into(),
        name: input.name.clone(),
        project_id: project_id.into(),
        session_id: session_id.clone().map(Into::into),
        directory: directory.clone(),
        trigger: input.trigger.clone(),
        tz: tz_of(&input.trigger),
        action,
        expires: None,
        status: AutomationStatus::Active,
        next_due_at: next_due(&input.trigger, now),
        run_count: 0,
        last_run_at: None,
        last_outcome: None,
        last_output: None,
        timeout,
        running: None,
        state: input.state.clone().flatten(),
        time: BlobImageTime { created: now, updated: now },
    };
    store.automation_create(&info).await?;
    Ok(Result::Ok(info))
}

/// Creation core for the plugin host (`experimental.automation.create`):
/// the created info, or the failure message carried by the route reply
/// (TS `Automation.InvalidError` reason / session-not-found message).
pub(super) async fn create_for_host(
    input: serde_json::Value,
    store: &Store,
    config: &Value,
) -> Result<serde_json::Value, String> {
    let parsed: CreateInput = serde_json::from_value(input).map_err(|error| format!("Automation invalid: {error}"))?;
    match create_typed(&parsed, store, config).await {
        Ok(Ok(info)) => serde_json::to_value(&info).map_err(|error| error.to_string()),
        Ok(Err((_, body))) => Err(reply_message(&body)),
        Err(error) => Err(error.to_string()),
    }
}

/// Extracts the `message` field from an HTTP error reply body.
fn reply_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value.get("message").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
}

/// List core for the plugin host (`experimental.automation.list`):
/// rows for an optional session/directory filter, or the failure
/// message (unknown session).
pub(super) async fn list_for_host(
    session_id: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> Result<serde_json::Value, String> {
    if let Some(id) = session_id
        && !store.get(id).await.map_err(|e| e.to_string())?.is_some()
    {
        return Err(format!("Session not found: {id}"));
    }
    let rows = store.automation_list(session_id, directory).await.map_err(|e| e.to_string())?;
    serde_json::to_value(&rows).map_err(|e| e.to_string())
}

/// Remove core for the plugin host (`experimental.automation.delete`):
/// `Ok(true)` when a row was deleted; unknown ids fail like the route.
pub(super) async fn remove_for_host(id: &str, store: &Store) -> Result<bool, String> {
    store.automation_remove(id).await.map_err(|e| e.to_string())
}

/// `GET /api/experimental/automation`
pub(super) async fn list(query: Option<&str>, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let session_id =
        params.iter().find(|(key, _)| key == "sessionID").map(|(_, value)| value.clone()).filter(|v| !v.is_empty());
    let directory =
        params.iter().find(|(key, _)| key == "directory").map(|(_, value)| value.clone()).filter(|v| !v.is_empty());
    if let Some(id) = &session_id
        && store.get(id).await?.is_none()
    {
        return missing_session(id);
    }
    let data = store.automation_list(session_id.as_deref(), directory.as_deref()).await?;
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

/// `GET /api/experimental/automation/:automationID`
pub(super) async fn get(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    match store.automation_get(id).await? {
        Some(info) => json(StatusCode::OK, serde_json::json!({ "data": info })),
        None => not_found(id),
    }
}

#[derive(Deserialize)]
struct UpdateInput {
    #[serde(default, deserialize_with = "present")]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    trigger: Option<Option<AutomationTrigger>>,
    #[serde(default, deserialize_with = "present")]
    action: Option<Option<AutomationActionInput>>,
    #[serde(default, deserialize_with = "present")]
    expires: Option<Option<serde_json::Value>>,
    #[serde(default, deserialize_with = "present")]
    timeout: Option<Option<serde_json::Value>>,
    #[serde(default, deserialize_with = "present")]
    state: Option<Option<serde_json::Value>>,
}

/// `PATCH /api/experimental/automation/:automationID`
pub(super) async fn update(
    id: &str,
    body: Incoming,
    store: &Store,
    config: &Value,
) -> error::Result<(StatusCode, Bytes)> {
    let input: UpdateInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: reason,
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    let mut info = match store.automation_get(id).await? {
        Some(info) => info,
        None => return not_found(id),
    };
    if let Some(Some(name)) = &input.name {
        if name.trim().is_empty() {
            return invalid("Name must not be empty".into());
        }
        info.name = name.clone();
    }
    if let Some(Some(trigger)) = &input.trigger {
        if let Some(reason) = validate_trigger(trigger) {
            return invalid(reason);
        }
        let effective_action = match &input.action {
            Some(Some(action_input)) => {
                action_from_input(action_input, info.session_id.as_ref().map(|id| id.0.as_str())).ok()
            }
            _ => None,
        };
        let minimum_action = effective_action.as_ref().unwrap_or(&info.action);
        if let Some(reason) = validate_every_minimum(trigger, minimum_action) {
            return invalid(reason);
        }
        if let Some(reason) = validate_event_trigger(trigger).await {
            return invalid(reason);
        }
        info.trigger = trigger.clone();
        info.tz = tz_of(trigger);
        info.next_due_at = next_due(trigger, opencode_util::time::now_ms() as f64);
        if info.status == AutomationStatus::Done {
            info.status = AutomationStatus::Active;
        }
    }
    if let Some(Some(action_input)) = &input.action {
        match action_from_input(action_input, info.session_id.as_ref().map(|id| id.0.as_str())) {
            Ok(action) => {
                if let AutomationAction::Code(code_action) = &action {
                    let owner = match &info.session_id {
                        Some(owner_id) => store.get(&owner_id.0).await?,
                        None => None,
                    };
                    if let Some(reply) = authorize_code_creation(code_action, owner.as_ref(), config, store).await? {
                        return Ok(reply);
                    }
                }
                info.action = action;
            }
            Err(reason) => return invalid(reason),
        }
    }
    if let Some(Some(value)) = &input.expires {
        if value == &serde_json::Value::Bool(false) {
            info.expires = None;
        } else if let Some(text) = value.as_str() {
            info.expires = parse_instant(text, opencode_util::time::now_ms() as f64);
            if info.status == AutomationStatus::Done {
                info.status = AutomationStatus::Active;
            }
        }
    }
    if let Some(Some(value)) = &input.timeout {
        if value == &serde_json::Value::Bool(false) {
            info.timeout = None;
        } else if let Some(text) = value.as_str() {
            info.timeout = duration_millis(text).map(|_| opencode_api_types::AutomationDuration(text.to_owned()));
        }
    }
    if let Some(state) = &input.state {
        info.state = state.clone().or(info.state.clone());
    }
    info.time.updated = opencode_util::time::now_ms() as f64;
    store.automation_replace(&info).await?;
    json(StatusCode::OK, serde_json::json!({ "data": info }))
}

async fn transition(id: &str, status: AutomationStatus, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let mut info = match store.automation_get(id).await? {
        Some(info) => info,
        None => return not_found(id),
    };
    info.status = status;
    info.time.updated = opencode_util::time::now_ms() as f64;
    if info.status == AutomationStatus::Active {
        info.next_due_at = next_due(&info.trigger, info.time.updated);
    }
    store.automation_replace(&info).await?;
    json(StatusCode::OK, serde_json::json!({ "data": info }))
}

/// `POST .../pause`
pub(super) async fn pause(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    transition(id, AutomationStatus::Paused, store).await
}

/// `POST .../resume`
pub(super) async fn resume(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    transition(id, AutomationStatus::Active, store).await
}

/// Shared execution core for manual `run` and the scheduler tick: bumps the
/// run counters, executes, and (only for scheduled runs) advances the next
/// due slot past `now` so missed slots are skipped, never burst (TS
/// `AutomationLifecycle` claim semantics, subset).
async fn run_once(
    mut info: AutomationInfo,
    store: &Store,
    coordinator: &super::coordinator::Coordinator,
    bus: &super::event_bus::EventBus,
    scheduled: bool,
) -> error::Result<AutomationInfo> {
    let now = opencode_util::time::now_ms() as f64;
    info.run_count += 1;
    info.last_run_at = Some(now);
    info.time.updated = now;
    if scheduled {
        info.next_due_at = next_due(&info.trigger, now);
    }
    match &info.action {
        // TS settles the run on launch (no outcome yet) and notes the bounded
        // `Exit code: …` output when the command exits, in the background.
        AutomationAction::Shell(shell) => {
            let (command, directory, id) = (shell.command.clone(), info.directory.clone(), info.id.0.clone());
            let store = store.clone();
            tokio::spawn(async move {
                let _ = settle_shell_run(&store, &id, &command, &directory).await;
            });
        }
        _ => match execute_action(&info, store, coordinator, bus).await {
            Ok(output) => {
                // TS records `fired` on prompt admission; there is no `succeeded` outcome.
                info.last_outcome = Some(opencode_api_types::AutomationOutcome::Fired);
                info.last_output = output;
                // `code` actions persist their returned state during execution;
                // re-read so this replace does not clobber it.
                #[allow(clippy::redundant_pattern_matching)]
                if matches!(info.action, AutomationAction::Code(_))
                    && let Some(stored) = store.automation_get(&info.id.0).await?
                {
                    info.state = stored.state;
                }
            }
            Err(message) => {
                info.last_outcome = Some(opencode_api_types::AutomationOutcome::Failed);
                info.last_output = Some(bounded_output(&message));
                // TS `codeFailed` counts the failure without pausing; a prompt
                // admission failure also records failed. Pausing is only for
                // missing-owner style failures handled at resolve time.
                if !matches!(info.action, AutomationAction::Code(_)) {
                    info.status = AutomationStatus::Paused;
                }
            }
        },
    }
    store.automation_replace(&info).await?;
    Ok(info)
}

/// `POST .../run`: executes the action once (TS `Automation.runNow`): `prompt`
/// admits into the target session and wakes it; `shell` runs unattended with
/// bounded output capture; `code` (Code Mode runtime) records a bounded failure.
pub(super) async fn run_now(
    id: &str,
    store: &Store,
    coordinator: &super::coordinator::Coordinator,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let info = match store.automation_get(id).await? {
        Some(info) => info,
        None => return not_found(id),
    };
    if info.status != AutomationStatus::Active {
        return invalid("Resume the automation before running it".into());
    }
    if matches!(info.trigger, AutomationTrigger::Event(_)) {
        return invalid("An event automation runs only when its event arrives".into());
    }
    let info = run_once(info, store, coordinator, bus, false).await?;
    json(StatusCode::OK, serde_json::json!({ "data": info }))
}

/// One scheduler pass (TS `Automation.tick` subset): fire every active timer
/// automation whose `next_due_at` has passed, exactly once each, advancing its
/// schedule. Returns how many runs fired. Event automations never fire here.
pub(super) async fn tick(
    store: &Store,
    coordinator: &super::coordinator::Coordinator,
    bus: &super::event_bus::EventBus,
) -> error::Result<usize> {
    let now = opencode_util::time::now_ms() as f64;
    let all = store.automation_list(None, None).await?;
    let mut fired = 0usize;
    for info in all {
        if info.status != AutomationStatus::Active {
            continue;
        }
        if matches!(info.trigger, AutomationTrigger::Event(_)) {
            continue;
        }
        let due = info.next_due_at.is_some_and(|due| due <= now);
        if !due {
            continue;
        }
        // Re-read to claim: a concurrent manual run may have advanced it.
        let Some(current) = store.automation_get(&info.id.0).await? else { continue };
        if current.status != AutomationStatus::Active || !current.next_due_at.is_some_and(|due| due <= now) {
            continue;
        }
        run_once(current, store, coordinator, bus, true).await?;
        fired += 1;
    }
    Ok(fired)
}

/// Bounded `lastOutput` (TS `AutomationCode.boundedOutput`): cap at 8 KiB.
fn bounded_output(text: &str) -> String {
    if text.len() <= 8192 { text.to_owned() } else { format!("{}…[truncated]", &text[..8192]) }
}

/// Background shell settlement (TS `runShell` second note): bounded
/// `Exit code: …` output; a late completion never overwrites a paused record.
async fn settle_shell_run(store: &Store, id: &str, command: &str, directory: &str) -> error::Result<()> {
    let output = match tokio::process::Command::new("sh").arg("-c").arg(command).current_dir(directory).output().await {
        Ok(output) => output,
        Err(error) => {
            if let Some(mut info) = store.automation_get(id).await?
                && info.status == AutomationStatus::Active
            {
                info.last_outcome = Some(opencode_api_types::AutomationOutcome::Failed);
                info.last_output = Some(bounded_output(&error.to_string()));
                info.time.updated = opencode_util::time::now_ms() as f64;
                store.automation_replace(&info).await?;
            }
            return Ok(());
        }
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let exit = output.status.code().unwrap_or(-1);
    let rendered = format!("Exit code: {exit}\n{text}");
    if let Some(mut info) = store.automation_get(id).await?
        && info.status == AutomationStatus::Active
    {
        info.last_outcome = Some(if exit == 0 {
            opencode_api_types::AutomationOutcome::Fired
        } else {
            opencode_api_types::AutomationOutcome::Failed
        });
        info.last_output = Some(bounded_output(&rendered));
        info.time.updated = opencode_util::time::now_ms() as f64;
        store.automation_replace(&info).await?;
    }
    Ok(())
}

/// Executes one automation action (TS `runAction` subset for manual runs).
async fn execute_action(
    info: &AutomationInfo,
    store: &Store,
    coordinator: &super::coordinator::Coordinator,
    bus: &super::event_bus::EventBus,
) -> Result<Option<String>, String> {
    use opencode_api_types::{SessionInboxDelivery, SessionInboxUser, SessionInboxUserPayload, tag};
    match &info.action {
        AutomationAction::Prompt(prompt) => {
            let target_id = prompt_target_session(info, &prompt.to)?;
            let Some(_session) = store.get(&target_id).await.map_err(|error| error.to_string())? else {
                return Err(format!("Session not found: {target_id}"));
            };
            let message_id = format!("msg_{}", opencode_api::id::ascending());
            let item = SessionInboxUser {
                id: message_id.clone().into(),
                session_id: target_id.clone().into(),
                time: Default::default(),
                r#type: tag::User,
                payload: SessionInboxUserPayload {
                    text: prompt.prompt.clone(),
                    files: None,
                    agents: None,
                    skills: None,
                    metadata: Some(
                        serde_json::json!({
                            "automation": { "id": info.id.0, "name": info.name, "run": info.run_count }
                        })
                        .as_object()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .collect(),
                    ),
                },
                delivery: SessionInboxDelivery::Steer,
            };
            match store.admit(item.clone()).await.map_err(|error| error.to_string())? {
                Ok(item) => {
                    super::event_bus::publish_inbox_enqueued(
                        bus,
                        &target_id,
                        &item.id.0,
                        super::event_bus::user_inbox_item(item.payload.clone(), item.delivery.clone()),
                    );
                    coordinator.wake(&target_id, super::coordinator::Promotable::Steer).await;
                    Ok(Some(message_id))
                }
                Err(_) => Err(format!("Prompt message ID conflicts with an existing durable record: {message_id}")),
            }
        }
        // Shell runs through the background spawn in `run_now`, never here.
        AutomationAction::Shell(_) => Ok(None),
        AutomationAction::Code(code) => run_code_action(info, code, store, coordinator, bus).await,
        AutomationAction::Unknown(_) => Err("Unknown automation action".into()),
    }
}

/// Executes a `code` action (TS `AutomationCode.run` subset): the creating
/// session authorizes tools; bindings are `{state, now, runs, args}` as
/// `input`; the result settles `{state?, done?, send?}` — `send.prompt` (with
/// optional `send.to`) admits into the target session like a prompt action.
async fn run_code_action(
    info: &AutomationInfo,
    code: &opencode_api_types::AutomationActionCode,
    store: &Store,
    coordinator: &super::coordinator::Coordinator,
    bus: &super::event_bus::EventBus,
) -> Result<Option<String>, String> {
    use opencode_api_types::{SessionInboxDelivery, SessionInboxUser, SessionInboxUserPayload, tag};
    let owner_id = info
        .session_id
        .as_ref()
        .map(|session| session.0.clone())
        .ok_or_else(|| "A code action needs a session".to_owned())?;
    let Some(owner) = store.get(&owner_id).await.map_err(|error| error.to_string())? else {
        return Err(format!("Session not found: {owner_id}"));
    };
    let scanned = super::automation_code::scan_tools(&code.code);
    let tools = super::automation_code::resolve_tools(&scanned)?;
    let ruleset = super::runner::ruleset_for(
        &serde_json::json!({}),
        owner.agent.as_ref().map(|agent| agent.0.as_str()).unwrap_or("build"),
        owner.permissions.as_ref(),
    );
    let timeout_ms = info.timeout.as_ref().and_then(|timeout| duration_millis(&timeout.0)).map(|ms| ms as u64);
    let bindings = serde_json::json!({
        "state": info.state.clone().unwrap_or(Value::Null),
        "now": opencode_util::time::now_ms() as f64,
        "runs": info.run_count,
        "args": code.args.clone().unwrap_or(Value::Null),
    });
    let outcome =
        super::automation_code::run_program(&code.code, bindings, &tools, &info.directory, &ruleset, timeout_ms)
            .await?;
    if let Some(state) = &outcome.state {
        let mut updated = info.clone();
        updated.state = Some(state.clone());
        store.automation_replace(&updated).await.map_err(|error| error.to_string())?;
        // `done: true` completes the automation (TS lifecycle `done`); the
        // preview records it as Done without further scheduling.
        if outcome.done {
            let mut finished = updated;
            finished.status = AutomationStatus::Done;
            store.automation_replace(&finished).await.map_err(|error| error.to_string())?;
        }
    }
    let Some(send) = &outcome.send else {
        // TS records the run logs as lastOutput (bounded); no logs → none.
        return Ok(outcome.output.clone());
    };
    let prompt_text = send.get("prompt").and_then(Value::as_str).ok_or_else(|| "send.prompt is required".to_owned())?;
    let target_id = match send.get("to") {
        Some(to) => {
            let target = AutomationTarget::Object(opencode_api_types::AutomationTargetObject {
                session: to.get("session").and_then(Value::as_str).unwrap_or("").into(),
            });
            prompt_target_session(info, &target).unwrap_or(owner_id.clone())
        }
        None => owner_id.clone(),
    };
    if store.get(&target_id).await.map_err(|error| error.to_string())?.is_none() {
        return Err(format!("Session not found: {target_id}"));
    }
    let message_id = format!("msg_{}", opencode_api::id::ascending());
    let item = SessionInboxUser {
        id: message_id.clone().into(),
        session_id: target_id.clone().into(),
        time: Default::default(),
        r#type: tag::User,
        payload: SessionInboxUserPayload {
            text: prompt_text.to_owned(),
            files: None,
            agents: None,
            skills: None,
            metadata: Some(
                serde_json::json!({
                    "automation": { "id": info.id.0, "name": info.name, "run": info.run_count }
                })
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect(),
            ),
        },
        delivery: SessionInboxDelivery::Steer,
    };
    match store.admit(item.clone()).await.map_err(|error| error.to_string())? {
        Ok(item) => {
            super::event_bus::publish_inbox_enqueued(
                bus,
                &target_id,
                &item.id.0,
                super::event_bus::user_inbox_item(item.payload.clone(), item.delivery.clone()),
            );
            coordinator.wake(&target_id, super::coordinator::Promotable::Steer).await;
            Ok(Some(message_id))
        }
        Err(_) => Err(format!("Prompt message ID conflicts with an existing durable record: {message_id}")),
    }
}

/// Resolves a prompt action's target session (TS `promptTarget` subset): an
/// explicit `to.session`, else the automation's own session.
fn prompt_target_session(info: &AutomationInfo, to: &AutomationTarget) -> Result<String, String> {
    match to {
        AutomationTarget::Object(target) if !target.session.0.is_empty() => Ok(target.session.0.clone()),
        AutomationTarget::Object2(_) => Err("A prompt to a subagent needs a session to be its parent".into()),
        _ => info
            .session_id
            .as_ref()
            .map(|session| session.0.clone())
            .ok_or_else(|| "A prompt action needs `to` when there is no session".into()),
    }
}

/// `DELETE /api/experimental/automation/:automationID`
pub(super) async fn remove(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if store.automation_remove(id).await? { Ok((StatusCode::NO_CONTENT, Bytes::new())) } else { not_found(id) }
}
