//! Session forms (`server.session` form routes): process-local registry like
//! TS `Form` service (Cache), with create/list/get/reply/cancel and the same
//! field/answer validation messages.

use std::collections::HashMap;

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    ConflictError, FormAlreadySettledError, FormAnswer, FormDetail, FormField, FormInfo, FormInvalidAnswerError,
    FormNotFoundError, FormState, FormStateAnswered, FormStateCancelled, FormStatePending, FormValue,
    InvalidRequestError, SessionNotFoundError, TaggedError,
};
use opencode_util::error;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::event_bus::{self, EventBus};
use super::json;
use super::session_store::Store;

#[derive(Clone)]
struct Entry {
    form: FormInfo,
    state: FormState,
}

static FORMS: std::sync::OnceLock<Mutex<HashMap<String, Entry>>> = std::sync::OnceLock::new();

fn forms() -> &'static Mutex<HashMap<String, Entry>> {
    FORMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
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

fn missing_form(form_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        FormNotFoundError {
            tag: FormNotFoundError::TAG.into(),
            id: form_id.to_owned(),
            message: format!("Form not found: {form_id}"),
        },
    )
}

fn field_type(field: &FormField) -> &str {
    field.tag()
}

fn field_key(field: &FormField) -> &str {
    field.key()
}

fn field_required(field: &FormField) -> bool {
    match field {
        FormField::String(f) => f.required.unwrap_or(false),
        FormField::Number(f) => f.required.unwrap_or(false),
        FormField::Integer(f) => f.required.unwrap_or(false),
        FormField::Boolean(f) => f.required.unwrap_or(false),
        FormField::Multiselect(f) => f.required.unwrap_or(false),
        FormField::External(_) => false,
        FormField::Unknown(_) => false,
    }
}

fn when_conditions(field: &FormField) -> Vec<opencode_api_types::FormWhen> {
    match field {
        FormField::String(f) => f.when.clone().unwrap_or_default(),
        FormField::Number(f) => f.when.clone().unwrap_or_default(),
        FormField::Integer(f) => f.when.clone().unwrap_or_default(),
        FormField::Boolean(f) => f.when.clone().unwrap_or_default(),
        FormField::Multiselect(f) => f.when.clone().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// TS `Form.validateFields` (create-time): non-empty, unique keys, and `when`
/// references to earlier fields with type-matching closed values.
fn validate_fields(fields: &[FormField]) -> Option<String> {
    if fields.is_empty() {
        return Some("Form must have at least one field".into());
    }
    let mut earlier: HashMap<String, FormField> = HashMap::new();
    let mut keys = std::collections::HashSet::new();
    for field in fields {
        let key = field_key(field);
        if !keys.insert(key.to_owned()) {
            return Some(format!("Duplicate form field key: {key}"));
        }
        if field_type(field) == "external" {
            continue;
        }
        for when in when_conditions(field) {
            let Some(target) = earlier.get(when.key.as_str()) else {
                return Some(format!("Form field condition must reference an earlier field: {key} -> {}", when.key));
            };
            if let Some(invalid) = validate_when(&when, target) {
                return Some(format!("{invalid}: {key} -> {}", when.key));
            }
        }
        earlier.insert(key.to_owned(), field.clone());
    }
    None
}

fn validate_when(when: &opencode_api_types::FormWhen, target: &FormField) -> Option<String> {
    let value = &when.value;
    match field_type(target) {
        "boolean" => {
            if !matches!(value, opencode_api_types::FormWhenValue::Bool(_)) {
                return Some("Form field condition value must be a boolean".into());
            }
        }
        "number" | "integer" => {
            if !matches!(value, opencode_api_types::FormWhenValue::Number(_)) {
                return Some("Form field condition value must be a number".into());
            }
        }
        _ => {
            let opencode_api_types::FormWhenValue::String(text) = value else {
                return Some("Form field condition value must be a string".into());
            };
            let (options, custom) = match target {
                FormField::Multiselect(f) => (Some(f.options.clone()), f.custom.unwrap_or(false)),
                FormField::String(f) => (f.options.clone(), f.custom.unwrap_or(false)),
                _ => (None, false),
            };
            let closed = match target {
                FormField::Multiselect(_) => !custom,
                _ => options.is_some() && !custom,
            };
            if closed && !options.as_ref().is_some_and(|opts| opts.iter().any(|option| option.value == *text)) {
                return Some("Form field condition value must be one of the field's options".into());
            }
        }
    }
    None
}

fn is_active(field: &FormField, answer: &FormAnswer) -> bool {
    when_conditions(field).iter().all(|when| {
        let Some(value) = answer.get(when.key.as_str()) else { return false };
        let hit = match value {
            FormValue::Array(items) => {
                items.iter().any(|item| form_value_matcheswhen(&FormValue::String(item.clone()), &when.value))
            }
            other => form_value_matcheswhen(other, &when.value),
        };
        match when.op {
            opencode_api_types::FormWhenOp::Eq => hit,
            opencode_api_types::FormWhenOp::Neq => !hit,
            opencode_api_types::FormWhenOp::Unknown(_) => false,
        }
    })
}

fn form_value_matcheswhen(left: &FormValue, right: &opencode_api_types::FormWhenValue) -> bool {
    match (left, right) {
        (FormValue::String(a), opencode_api_types::FormWhenValue::String(b)) => a == b,
        (FormValue::Number(a), opencode_api_types::FormWhenValue::Number(b)) => a == b,
        (FormValue::Bool(a), opencode_api_types::FormWhenValue::Bool(b)) => a == b,
        _ => false,
    }
}

/// TS `Form.validateAnswer` + `validateField`.
fn validate_answer(fields: &[FormField], answer: &FormAnswer) -> Option<String> {
    let known: std::collections::HashSet<&str> = fields.iter().map(field_key).collect();
    for key in answer.keys() {
        if !known.contains(key.as_str()) {
            return Some(format!("Unknown form field: {key}"));
        }
    }
    for field in fields {
        let key = field_key(field);
        let value = answer.get(key);
        if field_type(field) == "external" {
            if !matches!(value, Some(FormValue::Bool(true))) {
                return Some(format!("External form field must be acknowledged: {key}"));
            }
            continue;
        }
        let active = is_active(field, answer);
        let Some(value) = value else {
            if field_required(field) && active {
                return Some(format!("Missing required form field: {key}"));
            }
            continue;
        };
        if !active {
            return Some(format!("Form field is not active: {key}"));
        }
        if let Some(invalid) = validate_field_value(field, value) {
            return Some(invalid);
        }
    }
    None
}

fn shell_exit_number(value: &opencode_api_types::SessionMessageShellExit) -> f64 {
    match value {
        opencode_api_types::SessionMessageShellExit::Number(number) => *number,
        _ => 0.0,
    }
}

fn validate_field_value(field: &FormField, value: &FormValue) -> Option<String> {
    let key = field_key(field);
    match field {
        FormField::String(f) => {
            let FormValue::String(text) = value else {
                return Some(format!("Expected string for form field: {key}"));
            };
            if f.required.unwrap_or(false) && text.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if let Some(min) = f.min_length
                && (text.chars().count() as i64) < min
            {
                return Some(format!("Form field is too short: {key}"));
            }
            if let Some(max) = f.max_length
                && (text.chars().count() as i64) > max
            {
                return Some(format!("Form field is too long: {key}"));
            }
            if let Some(pattern) = &f.pattern {
                match regex::Regex::new(pattern) {
                    Ok(re) => {
                        if !re.is_match(text) {
                            return Some(format!("Form field does not match pattern: {key}"));
                        }
                    }
                    Err(_) => return Some(format!("Form field has invalid pattern: {key}")),
                }
            }
            if f.format.as_ref().is_some_and(|format| format.as_str() == "email") && !text.contains('@') {
                return Some(format!("Expected email for form field: {key}"));
            }
            if let Some(options) = &f.options
                && !f.custom.unwrap_or(false)
                && !options.iter().any(|option| option.value == *text)
            {
                return Some(format!("Invalid option for form field: {key}"));
            }
            None
        }
        FormField::Number(f) => {
            let FormValue::Number(number) = value else {
                return Some(format!("Expected number for form field: {key}"));
            };
            if !number.is_finite() {
                return Some(format!("Expected number for form field: {key}"));
            }
            if let Some(ref minimum) = f.minimum
                && *number < shell_exit_number(minimum)
            {
                return Some(format!("Form field is too small: {key}"));
            }
            if let Some(ref maximum) = f.maximum
                && *number > shell_exit_number(maximum)
            {
                return Some(format!("Form field is too large: {key}"));
            }
            None
        }
        FormField::Integer(f) => {
            let FormValue::Number(number) = value else {
                return Some(format!("Expected integer for form field: {key}"));
            };
            if !number.is_finite() || number.fract() != 0.0 {
                return Some(format!("Expected integer for form field: {key}"));
            }
            if let Some(ref minimum) = f.minimum
                && *number < shell_exit_number(minimum)
            {
                return Some(format!("Form field is too small: {key}"));
            }
            if let Some(ref maximum) = f.maximum
                && *number > shell_exit_number(maximum)
            {
                return Some(format!("Form field is too large: {key}"));
            }
            None
        }
        FormField::Boolean(_) => {
            if !matches!(value, FormValue::Bool(_)) {
                return Some(format!("Expected boolean for form field: {key}"));
            }
            None
        }
        FormField::Multiselect(f) => {
            let FormValue::Array(items) = value else {
                return Some(format!("Expected string array for form field: {key}"));
            };
            if f.required.unwrap_or(false) && items.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if let Some(min) = f.min_items
                && (items.len() as i64) < min
            {
                return Some(format!("Too few selections for form field: {key}"));
            }
            if let Some(max) = f.max_items
                && (items.len() as i64) > max
            {
                return Some(format!("Too many selections for form field: {key}"));
            }
            if !f.custom.unwrap_or(false) {
                for item in items {
                    if !f.options.iter().any(|option| option.value == *item) {
                        return Some(format!("Invalid option for form field: {key}"));
                    }
                }
            }
            None
        }
        FormField::External(_) => None,
        FormField::Unknown(_) => Some(format!("Unknown form field type: {key}")),
    }
}

/// `GET /api/session/:sessionID/form`: pending forms for the session.
/// Every pending form across sessions (`GET /api/form`).
pub(super) async fn pending_all() -> Vec<FormInfo> {
    forms()
        .lock()
        .await
        .values()
        .filter(|entry| matches!(entry.state, FormState::Pending(_)))
        .map(|entry| entry.form.clone())
        .collect()
}

pub(super) async fn list(session_id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if store.get(session_id).await?.is_none() {
        return missing_session(session_id);
    }
    let map = forms().lock().await;
    let data: Vec<FormInfo> = map
        .values()
        .filter(|entry| matches!(entry.state, FormState::Pending(_)) && entry.form.session_id == session_id)
        .map(|entry| entry.form.clone())
        .collect();
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

/// `POST /api/session/:sessionID/form`: create a pending form.
pub(super) async fn create(
    session_id: &str,
    body: Incoming,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        #[serde(default, deserialize_with = "present")]
        id: Option<Option<String>>,
        title: String,
        #[serde(default, deserialize_with = "present")]
        metadata: Option<Option<serde_json::Value>>,
        fields: Vec<FormField>,
    }
    let input: Input = match decode(body).await {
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
    if store.get(session_id).await?.is_none() {
        return missing_session(session_id);
    }
    let id = input.id.flatten().unwrap_or_else(|| format!("frm_{}", opencode_api::id::ascending()));
    if !id.starts_with("frm_") {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected a string starting with \"frm_\"\n  at [\"id\"]".into(),
                kind: Some("Payload".into()),
                field: None,
            },
        );
    }
    {
        let map = forms().lock().await;
        if map.contains_key(&id) {
            return json(
                StatusCode::CONFLICT,
                ConflictError {
                    tag: ConflictError::TAG.into(),
                    message: format!("Form already exists: {id}"),
                    resource: Some(id.clone()),
                },
            );
        }
    }
    if let Some(invalid) = validate_fields(&input.fields) {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: invalid,
                kind: None,
                field: Some("fields".into()),
            },
        );
    }
    let form = FormInfo {
        id: id.clone().into(),
        session_id: session_id.to_owned(),
        title: input.title,
        metadata: input.metadata.flatten().and_then(|value| serde_json::from_value(value).ok()),
        fields: input.fields,
    };
    forms()
        .lock()
        .await
        .insert(id.clone(), Entry { form: form.clone(), state: FormState::Pending(FormStatePending::default()) });
    event_bus::publish_form_created(bus, &form);
    json(StatusCode::OK, serde_json::json!({ "data": form }))
}

async fn owned_entry(
    session_id: &str,
    form_id: &str,
    store: &Store,
) -> error::Result<Result<Entry, (StatusCode, Bytes)>> {
    if store.get(session_id).await?.is_none() {
        return Ok(Err(missing_session(session_id)?));
    }
    let map = forms().lock().await;
    match map.get(form_id) {
        Some(entry) if entry.form.session_id == session_id => Ok(Ok(entry.clone())),
        _ => Ok(Err(missing_form(form_id)?)),
    }
}

/// `GET /api/session/:sessionID/form/:formID`
pub(super) async fn get(session_id: &str, form_id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    match owned_entry(session_id, form_id, store).await? {
        Ok(entry) => json(
            StatusCode::OK,
            serde_json::json!({
                "data": FormDetail {
                    id: entry.form.id,
                    session_id: entry.form.session_id,
                    title: entry.form.title,
                    metadata: entry.form.metadata,
                    fields: entry.form.fields,
                    state: entry.state,
                }
            }),
        ),
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/session/:sessionID/form/:formID/reply`
pub(super) async fn reply(
    session_id: &str,
    form_id: &str,
    body: Incoming,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        answer: FormAnswer,
    }
    let input: Input = match decode(body).await {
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
    let entry = match owned_entry(session_id, form_id, store).await? {
        Ok(entry) => entry,
        Err(reply) => return Ok(reply),
    };
    if !matches!(entry.state, FormState::Pending(_)) {
        return json(
            StatusCode::CONFLICT,
            FormAlreadySettledError {
                tag: FormAlreadySettledError::TAG.into(),
                id: form_id.to_owned(),
                message: format!("Form already settled: {form_id}"),
            },
        );
    }
    if let Some(invalid) = validate_answer(&entry.form.fields, &input.answer) {
        return json(
            StatusCode::BAD_REQUEST,
            FormInvalidAnswerError {
                tag: FormInvalidAnswerError::TAG.into(),
                id: form_id.to_owned(),
                message: invalid,
            },
        );
    }
    let next = FormState::Answered(FormStateAnswered { status: Default::default(), answer: input.answer.clone() });
    {
        let mut map = forms().lock().await;
        if let Some(stored) = map.get_mut(form_id) {
            stored.state = next;
        }
    }
    event_bus::publish_form_replied(bus, form_id, session_id, &input.answer);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// `DELETE /api/session/:sessionID/form/:formID?message=...`
pub(super) async fn cancel(
    session_id: &str,
    form_id: &str,
    query: Option<&str>,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let message = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(key, _)| key == "message")
        .map(|(_, value)| value.into_owned());
    let entry = match owned_entry(session_id, form_id, store).await? {
        Ok(entry) => entry,
        Err(reply) => return Ok(reply),
    };
    if !matches!(entry.state, FormState::Pending(_)) {
        return json(
            StatusCode::CONFLICT,
            FormAlreadySettledError {
                tag: FormAlreadySettledError::TAG.into(),
                id: form_id.to_owned(),
                message: format!("Form already settled: {form_id}"),
            },
        );
    }
    let next = FormState::Cancelled(FormStateCancelled { status: Default::default(), message });
    {
        let mut map = forms().lock().await;
        if let Some(stored) = map.get_mut(form_id) {
            stored.state = next;
        }
    }
    event_bus::publish_form_cancelled(bus, form_id, session_id);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}
