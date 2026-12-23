//! Authenticated HTTP boundary for sessions: create, admit, run, and read the active set.

use base64::Engine as _;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Method, Request, StatusCode};
use opencode_api_types::{
    AgentID, ConflictError, InvalidCursorError, InvalidRequestError, LocationPublicRef, MessageNotFoundError, ModelRef,
    PermissionRuleset, PromptAgentAttachment, PromptBase64, PromptFileAttachment, PromptFileSource,
    PromptInputFileAttachment, PromptSkillAttachment, SessionActive, SessionID, SessionInboxDelivery, SessionInboxUser,
    SessionInboxUserPayload, SessionInfo, SessionInterruptResponse, SessionMessageID, SessionMessageInfo,
    SessionMessagesResponse, SessionMessagesResponseCursor, SessionMetadata, SessionNotFoundError, TaggedError, js,
    tag,
};
use opencode_util::error;
use opencode_util::path::Flavor;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::coordinator::{Coordinator, Promotable};
use super::event_bus::{self, EventBus};
use super::session_store::{Rejection, Store};
use super::{json, location};

type Reply = error::Result<(StatusCode, Bytes)>;

pub(super) enum Route {
    Create,
    Active,
    Get(String),
    Prompt(String),
    Interrupt(String),
    Inbox(String),
    InboxCancel(String, String),
    InboxUpdate(String, String),
    Messages(String),
    Message(String, String),
    Synthetic(String),
    Shell(String),
    Skill(String),
    Command(String),
    Context(String),
    Background(String),
    Generate(String),
    Wait(String),
    SwitchAgent(String),
    SwitchModel(String),
    Update(String),
    Remove(String),
    Move(String),
    Compact(String),
    List,
    Fork(String),
    Diff(String),
    Log(String),
    View(String),
    Environment(String),
    Import,
    Export(String),
    InstructionList(String),
    InstructionPut(String, String),
    InstructionRemove(String, String),
    RevertStage(String),
    RevertClear(String),
    RevertCommit(String),
    FormList(String),
    FormCreate(String),
    FormGet(String, String),
    FormReply(String, String),
    FormCancel(String, String),
    ContextUsage(String),
    ContextRaw(String),
    PermissionCreate(String),
    PermissionList(String),
    PermissionGet(String, String),
    PermissionReply(String, String),
    Stats,
}

impl Route {
    pub(super) fn recognize(method: &Method, path: &str) -> Option<Self> {
        let path = path.strip_suffix('/').unwrap_or(path);
        if method == Method::POST && path == "/api/session" {
            return Some(Self::Create);
        }
        if matches!(*method, Method::GET | Method::HEAD) && path == "/api/session/active" {
            return Some(Self::Active);
        }
        if matches!(*method, Method::GET | Method::HEAD) && path == "/api/session" {
            return Some(Self::List);
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && method == Method::POST
            && let Some(id) = rest.strip_suffix("/wait")
        {
            return Some(Self::Wait(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && method == Method::POST
            && let Some(id) = rest.strip_suffix("/skill")
        {
            return Some(Self::Skill(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && matches!(*method, Method::GET | Method::HEAD)
            && let Some(id) = rest.strip_suffix("/log")
        {
            return Some(Self::Log(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && matches!(*method, Method::GET | Method::HEAD)
            && let Some(id) = rest.strip_suffix("/export")
        {
            return Some(Self::Export(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && matches!(*method, Method::GET | Method::HEAD)
            && let Some(id) = rest.strip_suffix("/context/usage")
        {
            return Some(Self::ContextUsage(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && matches!(*method, Method::GET | Method::HEAD)
            && let Some(id) = rest.strip_suffix("/context/raw")
        {
            return Some(Self::ContextRaw(id.into()));
        }
        if matches!(*method, Method::GET | Method::HEAD) && path == "/api/experimental/session/stats" {
            return Some(Self::Stats);
        }
        if method == Method::POST && path == "/api/experimental/session/import" {
            return Some(Self::Import);
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && matches!(*method, Method::GET | Method::HEAD)
            && let Some(id) = rest.strip_suffix("/instructions/entries")
        {
            return Some(Self::InstructionList(id.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && method == Method::PUT
            && let Some((id, key)) = rest.split_once("/instructions/entries/")
        {
            return Some(Self::InstructionPut(id.into(), key.into()));
        }
        if let Some(rest) = path.strip_prefix("/api/experimental/session/")
            && method == Method::DELETE
            && let Some((id, key)) = rest.split_once("/instructions/entries/")
        {
            return Some(Self::InstructionRemove(id.into(), key.into()));
        }
        let tail = path.strip_prefix("/api/session/")?;
        let (id, suffix) = tail.split_once('/').unwrap_or((tail, ""));
        match (method, suffix) {
            (&Method::POST, "prompt") => Some(Self::Prompt(id.into())),
            (&Method::POST, "synthetic") => Some(Self::Synthetic(id.into())),
            (&Method::POST, "command") => Some(Self::Command(id.into())),
            (&Method::POST, "background") => Some(Self::Background(id.into())),
            (&Method::POST, "generate") => Some(Self::Generate(id.into())),
            (&Method::GET | &Method::HEAD, "context") => Some(Self::Context(id.into())),
            (&Method::GET | &Method::HEAD, "diff") => Some(Self::Diff(id.into())),
            (&Method::POST, "shell") => Some(Self::Shell(id.into())),
            (&Method::POST, "agent") => Some(Self::SwitchAgent(id.into())),
            (&Method::POST, "model") => Some(Self::SwitchModel(id.into())),
            (&Method::PATCH, "") => Some(Self::Update(id.into())),
            (&Method::DELETE, "") => Some(Self::Remove(id.into())),
            (&Method::POST, "move") => Some(Self::Move(id.into())),
            (&Method::POST, "compact") => Some(Self::Compact(id.into())),
            (&Method::POST, "fork") => Some(Self::Fork(id.into())),
            (&Method::POST, "interrupt") => Some(Self::Interrupt(id.into())),
            (&Method::POST, "view") => Some(Self::View(id.into())),
            (&Method::POST, "revert/stage") => Some(Self::RevertStage(id.into())),
            (&Method::DELETE, "revert") => Some(Self::RevertClear(id.into())),
            (&Method::POST, "revert/commit") => Some(Self::RevertCommit(id.into())),
            (&Method::GET | &Method::HEAD, "form") => Some(Self::FormList(id.into())),
            (&Method::POST, "form") => Some(Self::FormCreate(id.into())),
            (&Method::GET | &Method::HEAD, rest) if rest.starts_with("form/") => {
                Some(Self::FormGet(id.into(), rest.strip_prefix("form/").unwrap_or("").into()))
            }
            (&Method::POST, rest) if rest.starts_with("form/") && rest.ends_with("/reply") => {
                let form_id = &rest["form/".len()..rest.len() - "/reply".len()];
                Some(Self::FormReply(id.into(), form_id.to_owned()))
            }
            (&Method::DELETE, rest) if rest.starts_with("form/") => {
                Some(Self::FormCancel(id.into(), rest.strip_prefix("form/").unwrap_or("").into()))
            }
            (&Method::POST, "permission") => Some(Self::PermissionCreate(id.into())),
            (&Method::GET | &Method::HEAD, "permission") => Some(Self::PermissionList(id.into())),
            (&Method::GET | &Method::HEAD, rest) if rest.starts_with("permission/") => {
                Some(Self::PermissionGet(id.into(), rest.strip_prefix("permission/").unwrap_or("").into()))
            }
            (&Method::POST, rest) if rest.starts_with("permission/") && rest.ends_with("/reply") => {
                let request_id = &rest["permission/".len()..rest.len() - "/reply".len()];
                Some(Self::PermissionReply(id.into(), request_id.to_owned()))
            }
            (&Method::PUT, "environment") => Some(Self::Environment(id.into())),
            (&Method::GET | &Method::HEAD, "inbox") => Some(Self::Inbox(id.into())),
            (&Method::DELETE, rest) if rest.starts_with("inbox/") => {
                Some(Self::InboxCancel(id.into(), rest.strip_prefix("inbox/").unwrap_or("").into()))
            }
            (&Method::PATCH, rest) if rest.starts_with("inbox/") => {
                Some(Self::InboxUpdate(id.into(), rest.strip_prefix("inbox/").unwrap_or("").into()))
            }
            // `export` lives under /api/experimental/session/:id/export (handled above).
            (&Method::GET | &Method::HEAD, "message") => Some(Self::Messages(id.into())),
            (&Method::GET | &Method::HEAD, rest) if rest.starts_with("message/") => {
                Some(Self::Message(id.into(), rest.strip_prefix("message/").unwrap_or("").into()))
            }
            (&Method::GET | &Method::HEAD, "") if id.starts_with("ses") || id.contains('%') => {
                Some(Self::Get(id.into()))
            }
            _ => None,
        }
    }

    pub(super) async fn respond(
        self,
        request: Request<Incoming>,
        store: &Store,
        coordinator: &Coordinator,
        bus: &EventBus,
        ai_client: &opencode_ai::Client,
        config: &serde_json::Value,
    ) -> Reply {
        let encoded = match &self {
            Self::Create => return create(request.into_body(), store).await,
            Self::Active => {
                let active = coordinator.active().await;
                let mut entries = indexmap::IndexMap::new();
                for id in active {
                    entries.insert(id, SessionActive { r#type: "running".into() });
                }
                return data(entries);
            }
            Self::List => return list(request.uri().query(), store).await,
            Self::Import => return import_session(request.into_body(), store).await,
            Self::Stats => return session_stats(request.uri().query(), store).await,
            Self::Get(id)
            | Self::Prompt(id)
            | Self::Interrupt(id)
            | Self::Inbox(id)
            | Self::Messages(id)
            | Self::Synthetic(id)
            | Self::Shell(id)
            | Self::Skill(id)
            | Self::Command(id)
            | Self::Context(id)
            | Self::Background(id)
            | Self::Generate(id)
            | Self::SwitchAgent(id)
            | Self::SwitchModel(id)
            | Self::Update(id)
            | Self::Remove(id)
            | Self::Move(id)
            | Self::Compact(id)
            | Self::Fork(id)
            | Self::Diff(id)
            | Self::Log(id)
            | Self::View(id)
            | Self::Environment(id)
            | Self::RevertStage(id)
            | Self::RevertClear(id)
            | Self::RevertCommit(id)
            | Self::FormList(id)
            | Self::FormCreate(id)
            | Self::ContextUsage(id)
            | Self::ContextRaw(id)
            | Self::PermissionCreate(id)
            | Self::PermissionList(id)
            | Self::Export(id)
            | Self::InstructionList(id)
            | Self::Wait(id) => id,
            Self::FormGet(id, _) | Self::FormReply(id, _) | Self::FormCancel(id, _) => id,
            Self::PermissionGet(id, _) | Self::PermissionReply(id, _) => id,
            Self::InstructionPut(id, _) | Self::InstructionRemove(id, _) => id,
            Self::InboxCancel(id, _) | Self::InboxUpdate(id, _) | Self::Message(id, _) => id,
        };
        let id = js::decode_component(encoded).unwrap_or_else(|| encoded.clone());
        if !id.starts_with("ses") {
            return invalid(
                StatusCode::BAD_REQUEST,
                "Params",
                "Expected a string starting with \"ses\"\n  at [\"sessionID\"]".into(),
            );
        }
        match self {
            Self::Get(_) => match store.get(&id).await? {
                Some(session) => data(session),
                None => not_found(id),
            },
            Self::Prompt(_) => prompt(id, request.into_body(), store, coordinator, bus).await,
            Self::Synthetic(_) => synthetic(id, request.into_body(), store, coordinator, bus).await,
            Self::Command(_) => command(id, request.into_body(), store, coordinator, bus).await,
            Self::Background(_) => match store.get(&id).await? {
                Some(_) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
                None => not_found(id),
            },
            Self::Generate(_) => generate(id, request.into_body(), store, ai_client, config, bus).await,
            Self::SwitchAgent(_) => switch_agent(id, request.into_body(), store, bus).await,
            Self::SwitchModel(_) => switch_model(id, request.into_body(), store, bus).await,
            Self::Update(_) => update_session(id, request.into_body(), store, bus, ai_client, config).await,
            Self::Move(_) => move_session(id, request.into_body(), store, coordinator, bus).await,
            Self::Compact(_) => compact_session(id, request.into_body(), store, coordinator, bus).await,
            Self::Fork(_) => fork_session(id, request.into_body(), store).await,
            Self::Diff(_) => session_diff(id, request.uri().query(), store).await,
            Self::Log(_) => unreachable!("session log streams via preview::event::session_log"),
            Self::Stats => unreachable!("session stats handled before the id match"),
            Self::View(_) => view_session(id, request.into_body(), store, bus).await,
            Self::Environment(_) => set_environment(id, request.into_body(), store).await,
            Self::Export(_) => export_session(id, request.uri().query(), store).await,
            Self::InstructionList(_) => match store.instruction_list(&id).await? {
                Some(entries) => data(entries),
                None => not_found(id),
            },
            Self::InstructionPut(_, key) => instruction_put(id, &key, request.into_body(), store).await,
            Self::InstructionRemove(_, key) => instruction_remove(id, &key, store).await,
            Self::RevertStage(_) => revert_stage(id, request.into_body(), store, coordinator, bus).await,
            Self::RevertClear(_) => revert_clear(id, store, coordinator, bus).await,
            Self::RevertCommit(_) => revert_commit(id, store, coordinator, bus).await,
            Self::FormList(_) => super::form::list(&id, store).await,
            Self::FormCreate(_) => super::form::create(&id, request.into_body(), store, bus).await,
            Self::FormGet(_, form_id) => super::form::get(&id, &form_id, store).await,
            Self::FormReply(_, form_id) => super::form::reply(&id, &form_id, request.into_body(), store, bus).await,
            Self::FormCancel(_, form_id) => super::form::cancel(&id, &form_id, request.uri().query(), store, bus).await,
            Self::ContextUsage(_) => context_usage(id, request.uri().query(), store, config).await,
            Self::ContextRaw(_) => context_raw(id, request.uri().query(), store, config).await,
            Self::PermissionCreate(_) => permission_create(id, request.into_body(), store, config, bus).await,
            Self::PermissionList(_) => match store.get(&id).await? {
                Some(_) => data(super::permission::list_for_session(&id).await),
                None => not_found(id),
            },
            Self::PermissionGet(_, request_id) => match super::permission::get_owned(&id, &request_id).await {
                Some(request) => {
                    let _ = &request_id;
                    data(request)
                }
                None => match store.get(&id).await? {
                    Some(_) => permission_missing(&request_id),
                    None => not_found(id),
                },
            },
            Self::PermissionReply(_, request_id) => {
                permission_reply(id, &request_id, request.into_body(), store, config, bus).await
            }
            Self::Remove(_) => {
                if store.get(&id).await?.is_none() {
                    return not_found(id);
                }
                coordinator.interrupt(&id, false).await;
                coordinator.await_idle(&id).await;
                super::permission::settle_session(&id, bus).await;
                match store.remove_session(&id).await? {
                    true => {
                        event_bus::publish_deleted(bus, &id);
                        let cleared_at = opencode_util::time::now_ms() as i64;
                        super::push::clear_session_notifications(&id, cleared_at).await;
                        Ok((StatusCode::NO_CONTENT, Bytes::new()))
                    }
                    false => not_found(id),
                }
            }
            Self::Context(_) => match store.context(&id).await? {
                Some(messages) => data(messages),
                None => not_found(id),
            },
            Self::Skill(_) => skill(id, request.into_body(), store, coordinator, bus).await,
            Self::Shell(_) => shell(id, request.into_body(), store, bus).await,
            Self::Interrupt(_) => interrupt(id, request.uri().query(), store, coordinator).await,
            Self::Wait(_) => match store.get(&id).await? {
                Some(_) => {
                    coordinator.await_idle(&id).await;
                    Ok((StatusCode::NO_CONTENT, Bytes::new()))
                }
                None => not_found(id),
            },
            Self::Inbox(_) => {
                // TS picks the read by the `x-opencode-capabilities` header
                // (`experimental-media-uri`), not by query: with refs, files
                // stay `media:` refs described with blob metadata. This
                // preview stores attachments inline (blob registered apart),
                // so both reads return the same rows; the header gate is kept
                // so future ref storage has its branch. Query strings are
                // ignored like TS (the list endpoint takes none).
                let _ = wants_media_refs(request.headers());
                match store.inbox(&id).await? {
                    Some(items) => data(items),
                    None => not_found(id),
                }
            }
            Self::InboxCancel(_, inbox_id) => inbox_cancel(id, &inbox_id, store, bus).await,
            Self::InboxUpdate(_, inbox_id) => {
                inbox_update(id, &inbox_id, request.into_body(), store, coordinator, bus).await
            }
            Self::Message(_, message_id) => message_get(id, &message_id, store).await,
            Self::Messages(_) => messages_page(id, request.uri().query(), store).await,
            Self::Active => unreachable!(),
            Self::Create => unreachable!(),
            Self::Import => unreachable!(),
            Self::List => unreachable!(),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Create {
    #[serde(default, deserialize_with = "present")]
    pub(super) id: Option<SessionID>,
    #[serde(default, rename = "parentID", deserialize_with = "present")]
    pub(super) parent_id: Option<SessionID>,
    #[serde(default, deserialize_with = "present")]
    pub(super) title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) agent: Option<AgentID>,
    #[serde(default, deserialize_with = "present")]
    pub(super) model: Option<ModelRef>,
    #[serde(default, deserialize_with = "present")]
    pub(super) location: Option<LocationPublicRef>,
    #[serde(default, deserialize_with = "present")]
    pub(super) metadata: Option<SessionMetadata>,
    #[serde(default, deserialize_with = "present")]
    pub(super) permissions: Option<PermissionRuleset>,
}

async fn create(body: Incoming, store: &Store) -> Reply {
    let input: Create = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    match create_from_input(input, store).await {
        Ok(session) => data(session),
        Err(reply) => reply,
    }
}

/// Shared session construction (HTTP create and the plugin host's
/// `session.create`): validates ids, adopts existing, resolves the parent
/// or the location/project, and inserts the row.
pub(super) async fn create_from_input(
    mut input: Create,
    store: &Store,
) -> Result<opencode_api_types::SessionInfo, Reply> {
    if [&input.id, &input.parent_id].into_iter().flatten().any(|id| !id.0.starts_with("ses")) {
        return Err(invalid(StatusCode::BAD_REQUEST, "Payload", "Expected a session ID starting with ses".into()));
    }
    let id = input.id.unwrap_or_else(|| format!("ses_{}", opencode_api::id::descending()).into());
    if let Some(existing) = store.get(&id.0).await.map_err(|e| internal(e))? {
        return Ok(existing);
    }
    let (location, project_id, subpath) = if let Some(parent_id) = &input.parent_id {
        let Some(parent) = store.get(&parent_id.0).await.map_err(|e| internal(e))? else {
            return Err(not_found(parent_id.0.clone()));
        };
        input.metadata = input.metadata.or(parent.metadata);
        input.permissions = input.permissions.or(parent.permissions);
        (parent.location, parent.project_id, parent.subpath)
    } else {
        let (location, root) =
            location::from_directory(input.location.as_ref().map(|value| value.directory.0.as_str()))
                .map_err(|e| internal_io(e))?;
        if let Err(error) = location::readable(&root) {
            return Err(location::lookup_error("session location", location, error));
        }
        let project = match super::startup::resolve_and_persist(store, &root).await {
            Ok(project) => project,
            Err(error) => {
                return Err(location::lookup_error(
                    "session project resolution",
                    location.clone(),
                    std::io::Error::other(error.to_string()),
                ));
            }
        };
        let path = Flavor::Posix.relative(&project.directory.0, &root);
        (location, project.id, (!path.is_empty()).then(|| path.into()))
    };
    let session = SessionInfo {
        id,
        parent_id: input.parent_id,
        project_id,
        agent: input.agent,
        model: input.model.map(|mut model| {
            model.variant.get_or_insert_with(|| "default".into());
            model
        }),
        title: input.title,
        subpath,
        metadata: input.metadata,
        permissions: input.permissions,
        location,
        ..Default::default()
    };
    store.create(session).await.map_err(|e| internal(e))
}

fn internal(error: impl std::fmt::Display) -> Reply {
    let _ = error;
    Ok((
        StatusCode::INTERNAL_SERVER_ERROR,
        Bytes::from(
            serde_json::to_vec(&opencode_api_types::UnknownError {
                tag: opencode_api_types::UnknownError::TAG.into(),
                message: "Server failed to handle the request. Check server logs for details.".into(),
                r#ref: Some(format!("err_{}", opencode_api::id::descending())),
            })
            .unwrap_or_default(),
        ),
    ))
}

fn internal_io(error: std::io::Error) -> Reply {
    internal(error)
}

#[derive(Deserialize)]
struct SkillInput {
    id: opencode_api_types::SkillID,
    #[serde(default, deserialize_with = "present")]
    resume: Option<bool>,
}

/// `POST /api/experimental/session/:sessionID/skill`: activate a builtin skill by
/// appending its `skill` message and resuming execution (unless `resume:false`).
/// Unknown skills are `SkillNotFoundError` (404). Disk-discovered skills resolve
/// through the same builtin table for now.
async fn skill(session_id: String, body: Incoming, store: &Store, coordinator: &Coordinator, bus: &EventBus) -> Reply {
    let input: SkillInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let id = input.id.as_str();
    let (name, content) = match id {
        "opencode" => ("OpenCode", include_str!("catalogs/assets/opencode.md")),
        "report" => ("Report", include_str!("catalogs/assets/report.md")),
        "browser" => ("Browser", include_str!("catalogs/assets/browser-skill.md")),
        "codemode-agents" => ("Code Mode agents", include_str!("catalogs/assets/codemode-agents.md")),
        _ => {
            return json(
                StatusCode::NOT_FOUND,
                opencode_api_types::SkillNotFoundError {
                    tag: opencode_api_types::SkillNotFoundError::TAG.into(),
                    skill: input.id.clone(),
                    message: format!("Skill not found: {id}"),
                },
            );
        }
    };
    event_bus::publish_skill_activated(bus, &session_id, id, name, content);
    let message = opencode_api_types::SessionMessageSkill {
        id: format!("msg_{}", opencode_api::id::ascending()).into(),
        metadata: None,
        time: Default::default(),
        r#type: tag::Skill,
        skill: input.id.clone(),
        name: name.into(),
        text: content.to_owned(),
    };
    let _ = store.append_message(&session_id, opencode_api_types::SessionMessageInfo::Skill(message)).await?;
    if input.resume != Some(false) && session.revert.is_none() {
        coordinator.wake_continued(&session_id).await;
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

#[derive(Deserialize)]
struct CommandInput {
    name: String,
    text: String,
    #[serde(default, deserialize_with = "present")]
    files: Option<Vec<PromptInputFileAttachment>>,
    #[serde(default, deserialize_with = "present")]
    agents: Option<Vec<PromptAgentAttachment>>,
    #[serde(default, deserialize_with = "present")]
    skills: Option<Vec<opencode_api_types::PromptInputSkillAttachment>>,
    #[serde(default, deserialize_with = "present")]
    delivery: Option<SessionInboxDelivery>,
}

/// `POST /api/session/:sessionID/command`: run a named command. Config commands
/// (document `commands` or `command(s)/**/*.md` templates) expand `$ARGUMENTS`/`$N` and
/// `` !`shell` `` interpolations, then prompt like a normal user message. Unknown
/// commands are `CommandNotFoundError`; a command's `agent`/`model` switch the
/// session durably before prompting, and `subagent` (or a subagent-mode agent)
/// spawns a child session instead — like TS `ConfigCommandPlugin`.
async fn command(
    session_id: String,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: CommandInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if matches!(input.delivery.as_ref(), Some(SessionInboxDelivery::Unknown(_))) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let root = session.location.directory.0.clone();
    let resolved = match resolve_command_template(&root, &input.name).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            // Plugin-registered commands (TS `Command.execute` over the
            // registry): run the plugin's execute with the TS invocation.
            let plugin_sources: Vec<_> = super::plugin::loaded_all(&root).await;
            for loaded in plugin_sources {
                if loaded.commands.iter().any(|c| c.name == input.name) {
                    let invocation = serde_json::json!({
                        "sessionID": session_id,
                        "prompt": {
                            "text": input.text,
                            "files": input.files,
                            "agents": input.agents,
                            "skills": input.skills,
                        },
                        "delivery": match &input.delivery {
                            Some(SessionInboxDelivery::Queue) => "queue",
                            _ => "steer",
                        },
                    });
                    // Plugin commands drive a synchronous JS session: run it
                    // off the HTTP runtime so a command that waits on a
                    // permission reply (or any long host call) does not
                    // starve the server that must deliver that reply.
                    let loaded = loaded.clone();
                    let command_name = input.name.clone();
                    let invoked_name = command_name.clone();
                    let invoked = tokio::task::spawn_blocking(move || {
                        let command_name = invoked_name;
                        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
                        match runtime {
                            Ok(runtime) => runtime.block_on(loaded.call_command(&command_name, invocation)),
                            Err(error) => Err(error.to_string()),
                        }
                    })
                    .await;
                    return match invoked {
                        Ok(Ok(_)) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
                        Ok(Err(message)) => json(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            opencode_api_types::CommandExecutionError {
                                tag: opencode_api_types::CommandExecutionError::TAG.into(),
                                command: command_name.clone(),
                                message,
                            },
                        ),
                        Err(error) => json(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            opencode_api_types::CommandExecutionError {
                                tag: opencode_api_types::CommandExecutionError::TAG.into(),
                                command: input.name.clone(),
                                message: format!("command task ended: {error}"),
                            },
                        ),
                    };
                }
            }
            return json(
                StatusCode::NOT_FOUND,
                opencode_api_types::CommandNotFoundError {
                    tag: opencode_api_types::CommandNotFoundError::TAG.into(),
                    command: input.name.clone(),
                    message: format!("Command not found: {}", input.name),
                },
            );
        }
        Err(reply) => return reply,
    };
    let template = resolved.template.clone();
    let text = match evaluate_command_template(&template, &input.text, &root).await {
        Ok(text) => text,
        Err(message) => {
            return json(
                StatusCode::INTERNAL_SERVER_ERROR,
                opencode_api_types::CommandExecutionError {
                    tag: opencode_api_types::CommandExecutionError::TAG.into(),
                    command: input.name.clone(),
                    message,
                },
            );
        }
    };
    let skills = match &input.skills {
        Some(requested) if !requested.is_empty() => match resolve_skill_attachments(requested) {
            Ok(skills) => Some(skills),
            Err(reply) => return reply,
        },
        _ => None,
    };
    let files = match &input.files {
        Some(inputs) => match materialize_attachments(inputs, &root, store).await {
            Ok(files) => {
                register_attachment_blobs(store, &session_id, &files).await;
                Some(files)
            }
            Err(reply) => return reply,
        },
        None => None,
    };
    // Command effects (TS `ConfigCommandPlugin`): a subagent command (or a
    // subagent-mode agent) spawns a child and prompts it there; otherwise the
    // command's agent/model switch this session durably before prompting.
    let is_subagent = resolved.subagent || resolved.agent_mode.as_deref() == Some("subagent");
    let target_session_id = if is_subagent {
        match spawn_subagent_child(store, &session, &resolved).await {
            Ok(child_id) => child_id,
            Err(reply) => return reply,
        }
    } else {
        if let Some(agent) = &resolved.agent
            && session.agent.as_ref().map(|current| &current.0) != Some(agent)
        {
            let previous = session.agent.clone();
            let agent_id: opencode_api_types::AgentID = agent.clone().into();
            let _ = store
                .update_session(
                    &session_id,
                    super::session_store::SessionPatch { agent: Some(agent_id.clone()), ..Default::default() },
                )
                .await?;
            event_bus::publish_agent_selected(bus, &session_id, agent_id, previous);
        }
        if let Some(model) = &resolved.model {
            let previous = session.model.clone();
            let _ = store
                .update_session(
                    &session_id,
                    super::session_store::SessionPatch { model: Some(model.clone()), ..Default::default() },
                )
                .await?;
            event_bus::publish_model_selected(bus, &session_id, model.clone(), previous);
        }
        session_id.clone()
    };
    let text = if is_subagent { format!("You are a subagent spawned by another session.\n{text}") } else { text };
    let id = format!("msg_{}", opencode_api::id::ascending());
    let item = SessionInboxUser {
        id: id.clone().into(),
        session_id: target_session_id.clone().into(),
        time: Default::default(),
        r#type: tag::User,
        payload: SessionInboxUserPayload { text, files, agents: input.agents, skills, metadata: None },
        delivery: input.delivery.clone().unwrap_or(SessionInboxDelivery::Steer),
    };
    let delivery = item.delivery.clone();
    match store.admit(item.clone()).await? {
        Ok(item) => {
            event_bus::publish_inbox_enqueued(
                bus,
                &target_session_id,
                &item.id.0,
                event_bus::user_inbox_item(item.payload.clone(), item.delivery.clone()),
            );
            let scope = match delivery {
                SessionInboxDelivery::Queue => Promotable::Input,
                _ => Promotable::Steer,
            };
            coordinator.wake(&target_session_id, scope).await;
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(Rejection::Missing) => not_found(session_id),
        Err(Rejection::Conflict) => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Prompt message ID conflicts with an existing durable record: {id}"),
                resource: Some(id),
            },
        ),
    }
}

/// Plugin-host `session.command` core (TS `sessions.command`): resolve the
/// command (template effects or a plugin execute), apply its routing, and
/// admit the prompt. Returns `Err(message)` mirroring the HTTP shapes
/// (`Session not found: …`, `Command not found: …`, execution failures).
pub(super) async fn command_for_host(
    session_id: &str,
    name: &str,
    text: &str,
    delivery: Option<SessionInboxDelivery>,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Result<(), String> {
    let Some(session) = store.get(session_id).await.map_err(|e| e.to_string())? else {
        return Err(format!("Session not found: {session_id}"));
    };
    let root = session.location.directory.0.clone();
    match resolve_command_template(&root, name).await {
        Ok(Some(resolved)) => {
            let expanded = evaluate_command_template(&resolved.template, text, &root).await?;
            let is_subagent = resolved.subagent || resolved.agent_mode.as_deref() == Some("subagent");
            let target_session_id = if is_subagent {
                spawn_subagent_child(store, &session, &resolved).await.map_err(|reply| {
                    let _ = reply;
                    "Failed to create subagent session".to_owned()
                })?
            } else {
                if let Some(agent) = &resolved.agent
                    && session.agent.as_ref().map(|current| &current.0) != Some(agent)
                {
                    let previous = session.agent.clone();
                    let agent_id: opencode_api_types::AgentID = agent.clone().into();
                    let _ = store
                        .update_session(
                            session_id,
                            super::session_store::SessionPatch { agent: Some(agent_id.clone()), ..Default::default() },
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    event_bus::publish_agent_selected(bus, session_id, agent_id, previous);
                }
                if let Some(model) = &resolved.model {
                    let previous = session.model.clone();
                    let _ = store
                        .update_session(
                            session_id,
                            super::session_store::SessionPatch { model: Some(model.clone()), ..Default::default() },
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    event_bus::publish_model_selected(bus, session_id, model.clone(), previous);
                }
                session_id.to_owned()
            };
            let final_text = if is_subagent {
                format!("You are a subagent spawned by another session.\n{expanded}")
            } else {
                expanded
            };
            let id = format!("msg_{}", opencode_api::id::ascending());
            let item = SessionInboxUser {
                id: id.clone().into(),
                session_id: SessionID::from(target_session_id.clone()),
                time: Default::default(),
                r#type: tag::User,
                payload: SessionInboxUserPayload {
                    text: final_text,
                    files: None,
                    agents: None,
                    skills: None,
                    metadata: None,
                },
                delivery: delivery.unwrap_or(SessionInboxDelivery::Steer),
            };
            let item_delivery = item.delivery.clone();
            match store.admit(item).await.map_err(|e| e.to_string())? {
                Ok(item) => {
                    event_bus::publish_inbox_enqueued(
                        bus,
                        &target_session_id,
                        &item.id.0,
                        event_bus::user_inbox_item(item.payload.clone(), item.delivery.clone()),
                    );
                    let scope = match item_delivery {
                        SessionInboxDelivery::Queue => Promotable::Input,
                        _ => Promotable::Steer,
                    };
                    coordinator.wake(&target_session_id, scope).await;
                    Ok(())
                }
                Err(_) => Err(format!("Session not found: {session_id}")),
            }
        }
        Ok(None) => {
            let sources: Vec<_> = super::plugin::loaded_all(&root).await;
            for loaded in sources {
                if loaded.commands.iter().any(|c| c.name == name) {
                    let invocation = serde_json::json!({
                        "sessionID": session_id,
                        "prompt": { "text": text },
                        "delivery": match delivery {
                            Some(SessionInboxDelivery::Queue) => "queue",
                            _ => "steer",
                        },
                    });
                    // Cross-plugin / template-adjacent execution from Rust.
                    // Same-plugin calls are dispatched in-session by the
                    // bridge and never reach here (re-entering the busy
                    // session lock from Rust would deadlock).
                    return loaded.call_command(name, invocation).await.map(|_| ());
                }
            }
            Err(format!("Command not found: {name}"))
        }
        Err(_) => Err(format!("Command not found: {name}")),
    }
}

/// A resolved command definition: template plus its routing effects.
struct ResolvedCommand {
    template: String,
    agent: Option<String>,
    agent_mode: Option<String>,
    model: Option<opencode_api_types::ModelRef>,
    subagent: bool,
    description: Option<String>,
}

/// Creates the child session for a subagent command (TS `sessions.create`
/// with parent + selected agent/model), returning its id.
async fn spawn_subagent_child(
    store: &Store,
    parent: &opencode_api_types::SessionInfo,
    resolved: &ResolvedCommand,
) -> Result<String, Reply> {
    let agent_id: opencode_api_types::AgentID = resolved
        .agent
        .clone()
        .map(opencode_api_types::AgentID::from)
        .or_else(|| parent.agent.clone())
        .unwrap_or_else(|| "build".into());
    let now = opencode_util::time::now_ms() as f64;
    let mut child = parent.clone();
    child.id = format!("ses_{}", opencode_api::id::ascending()).into();
    child.parent_id = Some(parent.id.clone());
    child.title = Some(resolved.description.clone().unwrap_or_default());
    child.agent = Some(agent_id);
    child.model = resolved.model.clone().or_else(|| parent.model.clone());
    child.permissions = None;
    child.time = opencode_api_types::SessionInfoTime { created: now, updated: now, ..Default::default() };
    child.outcome = None;
    child.revert = None;
    child.fork = None;
    match store.create(child).await {
        Ok(child) => Ok(child.id.0),
        Err(error) => Err(invalid(StatusCode::INTERNAL_SERVER_ERROR, "Payload", error.to_string())),
    }
}

/// Resolve a command's template from effective config entries for `root`: the last
/// document that defines it wins; otherwise `command(s)/**/*.md` under directory
/// entries (name = relative path without prefix/suffix, body = template).
async fn resolve_command_template(root: &str, name: &str) -> Result<Option<ResolvedCommand>, Reply> {
    let entries = match super::startup::entries_for(root).await {
        Ok(entries) => entries,
        Err(_) => return Ok(None),
    };
    let mut found: Option<ResolvedCommand> = None;
    for entry in &entries {
        match entry {
            opencode_api_types::ConfigEntry::Document(document) => {
                if let Some(commands) = &document.info.commands
                    && let Some(command) = commands.get(name)
                {
                    found = Some(ResolvedCommand {
                        template: command.template.clone(),
                        agent: command.agent.clone(),
                        agent_mode: None,
                        model: command.model.as_ref().and_then(|model| match model {
                            opencode_api_types::ConfigEntryDocumentInfoModel::Object(object) => {
                                Some(opencode_api_types::ModelRef {
                                    provider_id: opencode_api_types::ProviderID(object.provider_id.clone()),
                                    id: object.model.clone(),
                                    variant: object.variant.clone(),
                                })
                            }
                            opencode_api_types::ConfigEntryDocumentInfoModel::String(short) => {
                                let text = short.0.as_str();
                                let (provider, id) = text.split_once('/').unwrap_or(("", text));
                                Some(opencode_api_types::ModelRef {
                                    provider_id: opencode_api_types::ProviderID(provider.to_owned()),
                                    id: id.to_owned(),
                                    variant: None,
                                })
                            }
                            opencode_api_types::ConfigEntryDocumentInfoModel::Unknown(_) => None,
                        }),
                        subagent: command.subagent == Some(true) || command.subtask == Some(true),
                        description: command.description.clone(),
                    });
                }
            }
            opencode_api_types::ConfigEntry::Directory(directory) => {
                if let Some(template) = markdown_command_template(directory.path.as_str(), name).await {
                    found = Some(ResolvedCommand {
                        template,
                        agent: None,
                        agent_mode: None,
                        model: None,
                        subagent: false,
                        description: None,
                    });
                }
            }
            opencode_api_types::ConfigEntry::Unknown(_) => {}
        }
    }
    // Agent mode (TS `commandAgent?.mode === "subagent"`): resolve via the
    // effective catalog when the command names an agent.
    if let Some(resolved) = &mut found
        && let Some(agent) = &resolved.agent
    {
        resolved.agent_mode = command_agent_mode(root, agent).await;
    }
    Ok(found)
}

/// The mode of an agent id from effective config (`"subagent"` routes).
async fn command_agent_mode(root: &str, agent: &str) -> Option<String> {
    let entries = super::startup::entries_for(root).await.ok()?;
    for entry in entries.iter().rev() {
        if let opencode_api_types::ConfigEntry::Document(document) = entry
            && let Some(agents) = &document.info.agents
            && let Some(info) = agents.get(agent)
            && let Some(mode) = &info.mode
        {
            return Some(
                match mode {
                    opencode_api_types::AgentInfoMode::Subagent => "subagent",
                    opencode_api_types::AgentInfoMode::Primary => "primary",
                    opencode_api_types::AgentInfoMode::All => "all",
                    opencode_api_types::AgentInfoMode::Unknown(_) => return None,
                }
                .to_owned(),
            );
        }
    }
    None
}

async fn markdown_command_template(directory: &str, name: &str) -> Option<String> {
    for source in ["command", "commands"] {
        let dir = std::path::Path::new(directory).join(source);
        let mut files = Vec::new();
        collect_markdown_files(&dir, &mut files).await;
        files.sort();
        for file in files {
            if let Ok(content) = tokio::fs::read_to_string(&file).await {
                let relative = relative_command_name(directory, &file);
                if relative.as_deref() == Some(name)
                    && let Some((_, body)) = split_command_markdown(&content)
                {
                    return Some(body);
                }
            }
        }
    }
    None
}

async fn collect_markdown_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = tokio::fs::read_dir(dir).await else { return };
    let mut entries = entries;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.is_dir() {
            Box::pin(collect_markdown_files(&path, out)).await;
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

/// Command name for a markdown file under a config directory: relative to the
/// directory, without the `command/`/`commands/` prefix or the `.md` suffix.
fn relative_command_name(directory: &str, file: &std::path::Path) -> Option<String> {
    let relative = file.strip_prefix(directory).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    let stripped = text.strip_prefix("command/").or_else(|| text.strip_prefix("commands/")).unwrap_or(&text).to_owned();
    Some(stripped.strip_suffix(".md").unwrap_or(&stripped).to_owned())
}

/// Split frontmatter/body like the catalog markdown parser (body trimmed = template).
fn split_command_markdown(content: &str) -> Option<((), String)> {
    let rest = content.strip_prefix("---\n").or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        if text == "---" || text == "..." {
            return Some(((), rest[offset + line.len()..].trim().to_owned()));
        }
        offset += line.len();
    }
    None
}

/// TS `evaluateTemplate`: `$ARGUMENTS` = whole input, `$N` = Nth parsed argument (the
/// last placeholder consumes the rest), no-placeholder templates append the input, and
/// `` !`cmd` `` interpolations run in the session root.
async fn evaluate_command_template(template: &str, input: &str, root: &str) -> Result<String, String> {
    let args = parse_command_arguments(input);
    let placeholders: Vec<usize> = command_placeholders(template);
    let last = placeholders.iter().copied().max().unwrap_or(0);
    let mut text = String::new();
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        text.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(stripped) = after.strip_prefix("ARGUMENTS") {
            text.push_str(input);
            rest = stripped;
            continue;
        }
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            text.push('$');
            rest = after;
            continue;
        }
        let position: usize = digits.parse().unwrap_or(0);
        if position == 0 {
            text.push('$');
            rest = after;
            continue;
        }
        let arg_index = position - 1;
        if arg_index < args.len() {
            if position == last && last > 0 {
                text.push_str(&args[arg_index..].join(" "));
            } else {
                text.push_str(&args[arg_index]);
            }
        }
        rest = &after[digits.len()..];
    }
    text.push_str(rest);
    let text = if placeholders.is_empty() && !template.contains("$ARGUMENTS") && !input.trim().is_empty() {
        format!("{text}\n\n{input}").trim().to_owned()
    } else {
        text.trim().to_owned()
    };
    interpolate_shell(&text, root).await
}

fn command_placeholders(template: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for (index, c) in template.char_indices() {
        if c != '$' {
            continue;
        }
        let rest = &template[index + 1..];
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if !digits.is_empty()
            && let Ok(position) = digits.parse::<usize>()
            && position >= 1
        {
            out.push(position);
        }
    }
    out
}

/// Split command arguments on whitespace, keeping quoted strings and `[Image N]` whole.
fn parse_command_arguments(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            continue;
        }
        if c == '[' {
            // Possible `[Image N]` placeholder: keep through ']'.
            let start: String = std::iter::once(c).chain(chars.by_ref().take_while(|ch| *ch != ']')).collect();
            if start.starts_with("[Image") && start.ends_with(']') {
                if !current.is_empty() {
                    // Placeholder glued to text stays one argument (TS regex token).
                    current.push_str(&start);
                    current.push(']');
                } else {
                    out.push(format!("{start}]"));
                }
            } else {
                current.push_str(&start);
                current.push(']');
            }
            continue;
        }
        if c == '"' || c == '\'' {
            current.push(c);
            for next in chars.by_ref() {
                current.push(next);
                if next == c {
                    break;
                }
            }
            continue;
        }
        current.push(c);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out.into_iter().map(|arg| arg.trim_matches(|ch| ch == '"' || ch == '\'').to_owned()).collect()
}

async fn interpolate_shell(text: &str, root: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find("!`") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find('`') else {
            out.push_str(&rest[open..]);
            return Ok(out);
        };
        let source = &after[..close];
        let mut cmd = shell_command(root);
        let output = cmd
            .current_dir(root)
            .arg(source)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .await
            .map_err(|error| format!("Shell interpolation failed for {source:?}: {error}"))?;
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        out.push_str(&combined);
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[derive(Deserialize)]
pub(super) struct MoveInput {
    pub(super) directory: String,
    // `workspaceID` targets a future placement placement; accepted and ignored.
    #[serde(default, deserialize_with = "present", rename = "workspaceID")]
    #[allow(dead_code)]
    pub(super) workspace_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) delivery: Option<SessionInboxDelivery>,
}

/// `POST /api/session/:sessionID/move` (`SessionMove.move`): resolve the destination
/// project like a tool path, then either apply directly (idle/source unavailable:
/// cancel pending inbox, rewrite location) or admit a `move` inbox item for the
/// step-boundary handoff (active). Children in the same directory follow.
#[allow(clippy::too_many_lines)]
async fn move_session(
    session_id: String,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: MoveInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    move_session_input(session_id, input, store, coordinator, bus).await
}

/// Shared move core (HTTP route and the plugin host's `session.move`).
pub(super) async fn move_session_input(
    session_id: String,
    input: MoveInput,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    if matches!(input.delivery.as_ref(), Some(SessionInboxDelivery::Unknown(_))) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let source_directory = session.location.directory.0.clone();
    // Resolve like a tool path: `~` expands to the home directory, relative
    // paths resolve against the session's current directory.
    let trimmed = input.directory.trim();
    let expanded = if trimmed == "~" || trimmed.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        format!("{home}{}", &trimmed[1..])
    } else {
        trimmed.to_owned()
    };
    let (_, root) = match location::from_directory(Some(&expanded)) {
        Ok(value) => value,
        Err(error) => return location::lookup_error("session move destination", session.location.clone(), error),
    };
    // Destination must exist and be a directory (TS `DestinationNotFoundError` /
    // `DestinationNotDirectoryError` surface as `InvalidRequestError` 400).
    match tokio::fs::metadata(&root).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Not a directory: {root}"),
                    kind: None,
                    field: None,
                },
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Directory does not exist: {root}"),
                    kind: None,
                    field: None,
                },
            );
        }
        Err(_error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Directory is unavailable: {root}"),
                    kind: None,
                    field: None,
                },
            );
        }
    }
    let project = match super::startup::resolve_and_persist(store, &root).await {
        Ok(project) => project,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Directory is unavailable: {root}: {error}"),
                    kind: None,
                    field: None,
                },
            );
        }
    };
    let destination_directory = project.directory.0.clone();
    let subpath = if destination_directory.is_empty() || root == destination_directory {
        None
    } else {
        Flavor::Posix.relative(&destination_directory, &root).into()
    };
    let subpath = echo_subpath(subpath);
    let destination_value = serde_json::json!({
        "location": { "directory": root.clone() },
        "projectID": project.id.0,
        "subpath": subpath.clone(),
    });
    let active = coordinator.active().await.contains(&session_id);
    let source_is_dir = tokio::fs::metadata(&source_directory).await.is_ok_and(|m| m.is_dir());
    let mut admitted = false;
    if !active || !source_is_dir {
        match store
            .apply_move(
                &session_id,
                LocationPublicRef { directory: root.clone().into() },
                project.id.clone(),
                subpath.clone().map(Into::into),
            )
            .await?
        {
            Some(cancelled) => {
                for inbox_id in &cancelled {
                    event_bus::publish_inbox_cancelled_one(bus, &session_id, inbox_id);
                }
                event_bus::publish_moved(
                    bus,
                    &session_id,
                    opencode_api_types::LocationRef { directory: root.clone().into(), workspace_id: None },
                    project.id.clone(),
                    subpath.clone().map(Into::into),
                );
            }
            None => return not_found(session_id),
        }
    } else {
        let item_id = format!("msg_{}", opencode_api::id::ascending());
        let delivery = input.delivery.clone().unwrap_or(SessionInboxDelivery::Steer);
        if !store.admit_move(&session_id, &item_id, destination_value, delivery.clone()).await? {
            return not_found(session_id);
        }
        admitted = true;
        let scope = match delivery {
            SessionInboxDelivery::Queue => Promotable::Input,
            _ => Promotable::Steer,
        };
        coordinator.wake(&session_id, scope).await;
    }
    let _ = admitted;
    // Propagate to direct children in the source directory.
    for child_id in store.move_children(&session_id, &source_directory).await? {
        let child = match store.get(&child_id).await? {
            Some(child) => child,
            None => continue,
        };
        if child.location.directory.0 != source_directory {
            continue;
        }
        let mut body = serde_json::json!({ "directory": root.clone() });
        if let Some(delivery) = &input.delivery {
            body["delivery"] = serde_json::to_value(delivery).unwrap_or(serde_json::Value::Null);
        }
        let encoded = serde_json::to_vec(&body).unwrap_or_default();
        let _ = move_child(&child_id, encoded, store, coordinator, bus).await;
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

fn echo_subpath(value: Option<String>) -> Option<String> {
    value.filter(|path| !path.is_empty())
}

async fn move_child(
    session_id: &str,
    body: Vec<u8>,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: MoveInput = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(error) => return invalid(StatusCode::BAD_REQUEST, "Payload", error.to_string()),
    };
    let Some(session) = store.get(session_id).await? else { return not_found(session_id.to_owned()) };
    let source_directory = session.location.directory.0.clone();
    let (_, root) = match location::from_directory(Some(&input.directory)) {
        Ok(value) => value,
        Err(error) => return location::lookup_error("session move destination", session.location.clone(), error),
    };
    let project = match super::startup::resolve_and_persist(store, &root).await {
        Ok(project) => project,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Directory is unavailable: {root}: {error}"),
                    kind: None,
                    field: None,
                },
            );
        }
    };
    let subpath = if root == project.directory.0 {
        None
    } else {
        echo_subpath(Some(Flavor::Posix.relative(&project.directory.0, &root)))
    };
    let active = coordinator.active().await.iter().any(|id| id == session_id);
    let source_is_dir = tokio::fs::metadata(&source_directory).await.is_ok_and(|m| m.is_dir());
    if !active || !source_is_dir {
        match store
            .apply_move(
                session_id,
                LocationPublicRef { directory: root.clone().into() },
                project.id.clone(),
                subpath.clone().map(Into::into),
            )
            .await?
        {
            Some(cancelled) => {
                for inbox_id in &cancelled {
                    event_bus::publish_inbox_cancelled_one(bus, session_id, inbox_id);
                }
                event_bus::publish_moved(
                    bus,
                    session_id,
                    opencode_api_types::LocationRef { directory: root.clone().into(), workspace_id: None },
                    project.id.clone(),
                    subpath.clone().map(Into::into),
                );
            }
            None => return not_found(session_id.to_owned()),
        }
    } else {
        let item_id = format!("msg_{}", opencode_api::id::ascending());
        let dest = serde_json::json!({
            "location": { "directory": root.clone() },
            "projectID": project.id.0,
            "subpath": subpath.clone(),
        });
        let delivery = input.delivery.clone().unwrap_or(SessionInboxDelivery::Steer);
        if !store.admit_move(session_id, &item_id, dest, delivery.clone()).await? {
            return not_found(session_id.to_owned());
        }
        let scope = match delivery {
            SessionInboxDelivery::Queue => Promotable::Input,
            _ => Promotable::Steer,
        };
        coordinator.wake(session_id, scope).await;
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

#[derive(Deserialize)]
struct CompactInput {
    #[serde(default, deserialize_with = "present")]
    id: Option<SessionMessageID>,
    #[serde(default, deserialize_with = "present")]
    delivery: Option<SessionInboxDelivery>,
}

/// `POST /api/session/:sessionID/compact`: admit (idempotently) a compaction
/// request and wake execution. Revert commit and the summary run itself are
/// later slices; the control item stays pending until then.
async fn compact_session(
    session_id: String,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: CompactInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if let Some(id) = &input.id
        && !id.0.starts_with("msg_")
    {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Payload",
            "Expected a string starting with \"msg_\"\n  at [\"id\"]".into(),
        );
    }
    if matches!(input.delivery.as_ref(), Some(SessionInboxDelivery::Unknown(_))) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    if let Some(session) = store.get(&session_id).await?
        && session.revert.is_some()
    {
        // TS commits a staged revert before admitting compaction; the preview
        // has no staged revert yet, so this is unreachable in practice.
    }
    let item_id = input.id.map(|id| id.0).unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()));
    let delivery = input.delivery.clone().unwrap_or(SessionInboxDelivery::Steer);
    match store.admit_compaction(&item_id, &session_id, delivery.clone()).await? {
        Ok(item) => {
            event_bus::publish_compaction_enqueued(bus, &session_id, item.clone());
            let scope = match delivery {
                SessionInboxDelivery::Queue => Promotable::Input,
                _ => Promotable::Steer,
            };
            coordinator.wake(&session_id, scope).await;
            data(item)
        }
        Err(Rejection::Missing) => not_found(session_id),
        Err(Rejection::Conflict) => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Compaction input ID conflicts with an existing durable record: {item_id}"),
                resource: Some(item_id),
            },
        ),
    }
}

/// `GET /api/session` (`Session.list`): filtered/ordered page plus opaque
/// base64url JSON cursors. With a cursor, the carried filters/order win and the
/// other query params are ignored (TS `ListCursor.parse` replaces the input).
async fn list(query: Option<&str>, store: &Store) -> Reply {
    use base64::Engine as _;
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());

    let limit = match get("limit") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value >= 1 => value as usize,
            Ok(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a value greater than 0\n  at [\"limit\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
            Err(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a number\n  at [\"limit\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
        },
        None => 50,
    };
    let order = match get("order") {
        Some(value) if value == "asc" || value == "desc" => Some(value),
        Some(value) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Expected \"asc\" or \"desc\" for order, got {value:?}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
        None => None,
    };
    let archived = match get("archived") {
        Some(value) if value == "true" => Some(true),
        Some(value) if value == "false" => Some(false),
        Some(value) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Expected \"true\" or \"false\" for archived, got {value:?}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
        None => None,
    };
    let search = get("search");
    let parent_raw = get("parentID");
    let directory = get("directory");
    let project = get("project");
    let subpath = get("subpath");

    struct Page {
        order: Option<String>,
        search: Option<String>,
        parent_id: Option<Option<String>>,
        archived: Option<bool>,
        directory: Option<String>,
        project: Option<String>,
        subpath: Option<String>,
        anchor: Option<(String, f64, String)>,
    }
    let mut page = Page {
        order: order.clone(),
        search: search.clone(),
        parent_id: parent_raw.as_ref().map(|value| if value == "null" { None } else { Some(value.clone()) }),
        archived,
        directory: directory.clone(),
        project: project.clone(),
        subpath: subpath.clone(),
        anchor: None,
    };
    if let Some(cursor) = get("cursor") {
        let decoded = match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(cursor.as_bytes()) {
            Ok(bytes) => bytes,
            Err(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidCursorError {
                        tag: opencode_api_types::InvalidCursorError::TAG.into(),
                        message: "Invalid cursor".into(),
                    },
                );
            }
        };
        let value: serde_json::Value = match serde_json::from_slice(&decoded) {
            Ok(value) => value,
            Err(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidCursorError {
                        tag: opencode_api_types::InvalidCursorError::TAG.into(),
                        message: "Invalid cursor".into(),
                    },
                );
            }
        };
        let anchor = value.get("anchor");
        let (Some(anchor_id), Some(anchor_time), Some(anchor_direction)) = (
            anchor.and_then(|a| a.get("id")).and_then(serde_json::Value::as_str),
            anchor.and_then(|a| a.get("time")).and_then(serde_json::Value::as_f64),
            anchor.and_then(|a| a.get("direction")).and_then(serde_json::Value::as_str),
        ) else {
            return json(
                StatusCode::BAD_REQUEST,
                opencode_api_types::InvalidCursorError {
                    tag: opencode_api_types::InvalidCursorError::TAG.into(),
                    message: "Invalid cursor".into(),
                },
            );
        };
        if anchor_direction != "previous" && anchor_direction != "next" {
            return json(
                StatusCode::BAD_REQUEST,
                opencode_api_types::InvalidCursorError {
                    tag: opencode_api_types::InvalidCursorError::TAG.into(),
                    message: "Invalid cursor".into(),
                },
            );
        }
        page.order = value.get("order").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        page.search = value.get("search").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        page.parent_id = match value.get("parentID") {
            Some(serde_json::Value::Null) => Some(None),
            Some(value) => value.as_str().map(|text| Some(text.to_owned())),
            None => None,
        };
        page.archived = value.get("archived").and_then(serde_json::Value::as_bool);
        page.directory = value.get("directory").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        page.project = value.get("project").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        page.subpath = value.get("subpath").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        page.anchor = Some((anchor_id.to_owned(), anchor_time, anchor_direction.to_owned()));
    }

    let parent_ref = page.parent_id.as_ref().map(|value| value.as_deref());
    let rows = store
        .list_sessions(
            limit,
            page.order.as_deref(),
            page.search.as_deref(),
            parent_ref,
            page.archived,
            page.directory.as_deref(),
            page.project.as_deref(),
            page.subpath.as_deref(),
            page.anchor.as_ref().map(|(id, time, direction)| (id.as_str(), *time, direction.as_str())),
        )
        .await?;

    fn make_cursor(
        page: &PageView,
        anchor_id: &str,
        anchor_time: f64,
        direction: &str,
    ) -> opencode_api_types::SessionsCursor {
        let mut object = serde_json::Map::new();
        if let Some(order) = &page.order {
            object.insert("order".into(), serde_json::Value::String(order.clone()));
        }
        if let Some(search) = &page.search {
            object.insert("search".into(), serde_json::Value::String(search.clone()));
        }
        if let Some(parent) = &page.parent_id {
            object.insert(
                "parentID".into(),
                parent.as_ref().map_or(serde_json::Value::Null, |value| serde_json::Value::String(value.clone())),
            );
        }
        if let Some(archived) = page.archived {
            object.insert("archived".into(), serde_json::Value::Bool(archived));
        }
        if let Some(directory) = &page.directory {
            object.insert("directory".into(), serde_json::Value::String(directory.clone()));
        }
        if let Some(project) = &page.project {
            object.insert("project".into(), serde_json::Value::String(project.clone()));
        }
        if let Some(subpath) = &page.subpath {
            object.insert("subpath".into(), serde_json::Value::String(subpath.clone()));
        }
        object.insert(
            "anchor".into(),
            serde_json::json!({ "id": anchor_id, "time": anchor_time, "direction": direction }),
        );
        let text = serde_json::Value::Object(object).to_string();
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.as_bytes()).into()
    }
    struct PageView {
        order: Option<String>,
        search: Option<String>,
        parent_id: Option<Option<String>>,
        archived: Option<bool>,
        directory: Option<String>,
        project: Option<String>,
        subpath: Option<String>,
    }
    let view = PageView {
        order: page.order.clone(),
        search: page.search.clone(),
        parent_id: page.parent_id.clone(),
        archived: page.archived,
        directory: page.directory.clone(),
        project: page.project.clone(),
        subpath: page.subpath.clone(),
    };
    let previous = rows.first().map(|first| make_cursor(&view, &first.id.0, first.time.updated, "previous"));
    let next = rows.last().map(|last| make_cursor(&view, &last.id.0, last.time.updated, "next"));
    // TS returns the SessionsResponse at the root (no `data` wrapper) for this endpoint.
    let response = opencode_api_types::SessionsResponse {
        data: rows,
        cursor: opencode_api_types::SessionsResponseCursor { previous: Some(previous), next: Some(next) },
    };
    let body = match serde_json::to_vec(&response) {
        Ok(bytes) => bytes,
        Err(error) => return invalid(StatusCode::INTERNAL_SERVER_ERROR, "Payload", error.to_string()),
    };
    Ok((StatusCode::OK, Bytes::from(body)))
}

#[derive(Deserialize)]
struct ForkInput {
    #[serde(default, deserialize_with = "present")]
    before: Option<SessionMessageID>,
}

/// `POST /api/session/:sessionID/fork`: copy settled history into a new session.
/// Missing parent/message are 404; an empty history is `InvalidRequestError`
/// (`kind: "empty_session"`), like TS.
async fn fork_session(session_id: String, body: Incoming, store: &Store) -> Reply {
    use super::session_store::ForkOutcome;
    let input: ForkInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if let Some(before) = &input.before
        && !before.0.starts_with("msg_")
    {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Payload",
            "Expected a string starting with \"msg_\"\n  at [\"before\"]".into(),
        );
    }
    let new_id = format!("ses_{}", opencode_api::id::descending());
    match store.fork_session(&session_id, &new_id, input.before.as_ref().map(|id| id.0.as_str())).await? {
        ForkOutcome::Created(session) => data(*session),
        ForkOutcome::MissingParent => not_found(session_id),
        ForkOutcome::MissingMessage => {
            let before = input.before.map(|id| id.0).unwrap_or_default();
            json(
                StatusCode::NOT_FOUND,
                MessageNotFoundError {
                    tag: MessageNotFoundError::TAG.into(),
                    session_id: session_id.clone(),
                    message_id: before.clone(),
                    message: format!("Message not found: {before}"),
                },
            )
        }
        ForkOutcome::Empty => json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Cannot fork empty session: {session_id}"),
                kind: Some("empty_session".into()),
                field: None,
            },
        ),
    }
}

/// `GET /api/session/:sessionID/diff`: per-turn file diffs. Range resolution and
/// errors mirror TS `SessionDiff.turn`; without captured snapshots (the runner
/// does not capture them yet) the diff itself is empty.
async fn session_diff(session_id: String, query: Option<&str>, store: &Store) -> Reply {
    use super::session_store::DiffRange;
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    if let Some(from) = get("from")
        && !from.starts_with("msg_")
    {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Query",
            "Expected a string starting with \"msg_\"\n  at [\"from\"]".into(),
        );
    }
    if let Some(to) = get("to")
        && !to.starts_with("msg_")
    {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Query",
            "Expected a string starting with \"msg_\"\n  at [\"to\"]".into(),
        );
    }
    if let Some(raw) = get("context")
        && raw.parse::<i64>().map_or(true, |value| value < 0)
    {
        return invalid(StatusCode::BAD_REQUEST, "Query", "Expected a non-negative integer\n  at [\"context\"]".into());
    }
    let range = match store.diff_range(&session_id, get("from").as_deref(), get("to").as_deref()).await? {
        Some(range) => range,
        None => return not_found(session_id),
    };
    match range {
        DiffRange::Empty => data(Vec::<opencode_api_types::FileDiffInfo>::new()),
        DiffRange::Steps { from, to } => {
            let context = get("context").and_then(|raw| raw.parse::<i64>().ok()).unwrap_or(2_147_483_647);
            let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
            let root = session.location.directory.0.clone();
            let diffs = super::snapshot::diff(&root, &session.project_id.0, &from, &to, context, None).await;
            data(diffs)
        }
        DiffRange::Missing { id } => json(
            StatusCode::NOT_FOUND,
            MessageNotFoundError {
                tag: MessageNotFoundError::TAG.into(),
                session_id: session_id.clone(),
                message_id: id.clone(),
                message: format!("Message not found: {id}"),
            },
        ),
        DiffRange::NotUser { field, id } => json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Message {id} is not a user message"),
                kind: None,
                field: Some(field),
            },
        ),
        DiffRange::Precedes { last, anchor } => json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Message {last} precedes {anchor}"),
                kind: None,
                field: Some("to".into()),
            },
        ),
        DiffRange::SpansLocation => json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Turn range spans a location change".into(),
                kind: None,
                field: Some("to".into()),
            },
        ),
    }
}

#[derive(Deserialize)]
struct ViewInput {
    idle: f64,
}

/// `POST /api/session/:sessionID/view`: mark the observed idle transition as
/// viewed (monotone watermark; stale/newer-than-idle values are no-ops).
async fn view_session(session_id: String, body: Incoming, store: &Store, bus: &EventBus) -> Reply {
    let input: ViewInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    match store.mark_viewed(&session_id, input.idle).await? {
        Some(true) => {
            event_bus::publish_viewed(bus, &session_id, input.idle);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Some(false) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        None => not_found(session_id),
    }
}

#[derive(Deserialize)]
struct EnvironmentInput {
    variables: std::collections::HashMap<String, String>,
}

/// `PUT /api/session/:sessionID/environment`: replace the process environment
/// used by this session's shell commands (process-local map, like TS).
async fn set_environment(session_id: String, body: Incoming, store: &Store) -> Reply {
    let input: EnvironmentInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    super::environments().lock().await.insert(session_id, input.variables);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

fn is_settled(message: &SessionMessageInfo) -> bool {
    match message {
        // TS `isSettled` only excludes running assistant/shell/compaction rows;
        // idle markers transfer like any other settled message.
        SessionMessageInfo::Idle(_) => true,
        SessionMessageInfo::Assistant(assistant) => assistant.time.completed.is_some(),
        SessionMessageInfo::Shell(shell) => shell.status != opencode_api_types::SessionMessageShellStatus::Running,
        SessionMessageInfo::Compaction(compaction) => {
            !matches!(compaction, opencode_api_types::SessionMessageCompaction::Running(_))
        }
        _ => true,
    }
}

/// `GET /api/session/:sessionID/export` (`SessionTransfer.export`): settled
/// messages ascending; `sanitize=true` redacts text/metadata like TS.
async fn export_session(session_id: String, query: Option<&str>, store: &Store) -> Reply {
    let sanitize = query.unwrap_or("").split('&').any(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        key == "sanitize" && value == "true"
    });
    let Some(info) = store.get(&session_id).await? else { return not_found(session_id) };
    // `context` already returns durable seq order (oldest first).
    let mut messages = store.context(&session_id).await?.unwrap_or_default();
    messages.retain(is_settled);
    if sanitize {
        for message in &mut messages {
            sanitize_message(message);
        }
        let mut info = info.clone();
        sanitize_info(&mut info);
        return data(opencode_api_types::SessionTransferData { info, messages });
    }
    data(opencode_api_types::SessionTransferData { info, messages })
}

fn redact(kind: &str, id: &str, value: &str) -> String {
    if value.trim().is_empty() { value.to_owned() } else { format!("[redacted:{kind}:{id}]") }
}

fn sanitize_info(info: &mut SessionInfo) {
    if let Some(title) = &info.title {
        info.title = Some(redact("session-title", &info.id.0, title));
    }
    if let Some(metadata) = &info.metadata
        && !metadata.is_empty()
    {
        let mut next = indexmap::IndexMap::new();
        next.insert("redacted".into(), serde_json::Value::String(format!("session-metadata:{}", info.id.0)));
        info.metadata = Some(next);
    }
    let directory = redact("session-directory", &info.id.0, &info.location.directory.0);
    info.location.directory = format!("/{directory}").into();
    if let Some(revert) = &mut info.revert
        && let Some(files) = &mut revert.files
    {
        for (index, file) in files.iter_mut().enumerate() {
            file.file = redact("revert-file", &index.to_string(), &file.file);
            file.patch = redact("revert-patch", &index.to_string(), &file.patch);
        }
    }
}

fn sanitize_message(message: &mut SessionMessageInfo) {
    match message {
        SessionMessageInfo::User(user) => {
            user.text = redact("text", &user.id.0, &user.text);
            if let Some(files) = &mut user.files {
                for (index, file) in files.iter_mut().enumerate() {
                    file.data = opencode_api_types::PromptBase64(String::new());
                    file.source =
                        opencode_api_types::PromptFileSource::Inline(opencode_api_types::PromptFileSourceInline {
                            r#type: Default::default(),
                        });
                    if let Some(name) = &file.name {
                        file.name = Some(redact("file-name", &index.to_string(), name));
                    }
                    if let Some(description) = &file.description {
                        file.description = Some(redact("file-description", &index.to_string(), description));
                    }
                }
            }
        }
        SessionMessageInfo::Synthetic(synthetic) => {
            synthetic.text = redact("synthetic", &synthetic.id.0, &synthetic.text);
            if let Some(description) = &synthetic.description {
                synthetic.description = Some(redact("synthetic-description", &synthetic.id.0, description));
            }
        }
        SessionMessageInfo::Assistant(assistant) => {
            for part in &mut assistant.content {
                match part {
                    opencode_api_types::SessionMessageAssistantContentItem::Text(text_part) => {
                        text_part.text = redact("text", &assistant.id.0, &text_part.text);
                        if text_part.native.is_some() {
                            text_part.native = Some(indexmap::IndexMap::from([(
                                "redacted".to_owned(),
                                serde_json::Value::String(format!("text-native:{}", assistant.id.0)),
                            )]));
                        }
                    }
                    opencode_api_types::SessionMessageAssistantContentItem::Reasoning(reasoning) => {
                        reasoning.text = redact("reasoning", &assistant.id.0, &reasoning.text);
                        if reasoning.native.is_some() {
                            reasoning.native = Some(indexmap::IndexMap::from([(
                                "redacted".to_owned(),
                                serde_json::Value::String(format!("reasoning-native:{}", assistant.id.0)),
                            )]));
                        }
                    }
                    opencode_api_types::SessionMessageAssistantContentItem::Tool(tool) if tool.native.is_some() => {
                        tool.native = Some(indexmap::IndexMap::from([(
                            "redacted".to_owned(),
                            serde_json::Value::String(format!("tool-native:{}", assistant.id.0)),
                        )]));
                    }
                    opencode_api_types::SessionMessageAssistantContentItem::Tool(_) => {
                        // Tool state input/output redaction mirrors TS sanitizeToolState;
                        // the generated state type is left intact in this slice.
                    }
                    _ => {}
                }
            }
        }
        SessionMessageInfo::Shell(shell) => {
            shell.command = redact("shell-command", &shell.id.0, &shell.command);
            if let Some(output) = &mut shell.output {
                output.output = redact("shell-output", &shell.id.0, &output.output);
            }
        }
        SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Completed(done)) => {
            done.summary = redact("compaction-summary", &done.id.0, &done.summary);
        }
        _ => {}
    }
    // metadata redaction for message-level metadata maps.
    let id = message.id().to_owned();
    let apply = |metadata: &mut Option<indexmap::IndexMap<String, serde_json::Value>>| {
        if let Some(meta) = metadata
            && !meta.is_empty()
        {
            let mut next = indexmap::IndexMap::new();
            next.insert("redacted".into(), serde_json::Value::String(format!("message-metadata:{id}")));
            *metadata = Some(next);
        }
    };
    match message {
        SessionMessageInfo::User(m) => apply(&mut m.metadata),
        SessionMessageInfo::Synthetic(m) => apply(&mut m.metadata),
        SessionMessageInfo::Assistant(m) => apply(&mut m.metadata),
        SessionMessageInfo::Shell(m) => apply(&mut m.metadata),
        SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Completed(done)) => {
            apply(&mut done.metadata)
        }
        SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Running(running)) => {
            apply(&mut running.metadata)
        }
        SessionMessageInfo::Compaction(opencode_api_types::SessionMessageCompaction::Failed(failed)) => {
            apply(&mut failed.metadata)
        }
        _ => {}
    }
}

/// `POST /api/experimental/session/import` (`SessionTransfer.import`): insert a
/// transferred session + settled messages at the requested location.
async fn import_session(body: Incoming, store: &Store) -> Reply {
    use super::session_store::ImportOutcome;
    #[derive(Deserialize)]
    struct ImportBody {
        info: SessionInfo,
        messages: Vec<SessionMessageInfo>,
        #[serde(default, deserialize_with = "present")]
        location: Option<LocationPublicRef>,
    }
    let input: ImportBody = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    let requested = input.location.unwrap_or_else(|| {
        let cwd = std::env::current_dir().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
        LocationPublicRef { directory: cwd.into() }
    });
    let (_, root) = match location::from_directory(Some(requested.directory.0.as_str())) {
        Ok(value) => value,
        Err(error) => return location::lookup_error("session import", requested, error),
    };
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("session import", requested, error);
    }
    let project = match super::startup::resolve_and_persist(store, &root).await {
        Ok(project) => project,
        Err(error) => {
            return location::lookup_error("session import", requested, std::io::Error::other(error.to_string()));
        }
    };
    let settled: Vec<SessionMessageInfo> = input.messages.into_iter().filter(is_settled).collect();
    let subpath = if root == project.directory.0 {
        None
    } else {
        let relative = Flavor::Posix.relative(&project.directory.0, &root);
        (!relative.is_empty()).then(|| relative.into())
    };
    match store.import_session(&input.info, &settled, requested, project.id.clone(), subpath).await? {
        ImportOutcome::Created(info) => data(*info),
        ImportOutcome::SessionConflict => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Session already exists: {}", input.info.id.0),
                resource: Some(input.info.id.0.clone()),
            },
        ),
        ImportOutcome::MessageConflict => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Session messages already exist: {}", input.info.id.0),
                resource: Some(input.info.id.0.clone()),
            },
        ),
        ImportOutcome::MissingParent(parent_id) => not_found(parent_id),
    }
}

fn valid_instruction_key(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-')
}

#[derive(Deserialize)]
struct InstructionPutInput {
    value: serde_json::Value,
}

/// `PUT .../instructions/entries/:key`: attach/replace one entry (256KiB limit).
async fn instruction_put(session_id: String, key: &str, body: Incoming, store: &Store) -> Reply {
    let decoded_key = js::decode_component(key).unwrap_or_else(|| key.to_owned());
    if !valid_instruction_key(&decoded_key) {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Params",
            "Expected a string matching the RegExp ^[a-z0-9][a-z0-9._-]*$\n  at [\"key\"]".into(),
        );
    }
    let input: InstructionPutInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    let actual = serde_json::to_string(&input.value).map(|text| text.len()).unwrap_or(0);
    if actual > super::session_store::MAX_INSTRUCTION_VALUE_BYTES {
        return json(
            StatusCode::PAYLOAD_TOO_LARGE,
            opencode_api_types::InstructionEntryValueTooLargeError {
                tag: opencode_api_types::InstructionEntryValueTooLargeError::TAG.into(),
                actual_bytes: actual as i64,
                max_bytes: super::session_store::MAX_INSTRUCTION_VALUE_BYTES as i64,
                message: format!(
                    "Instruction entry value is {actual} bytes; the limit is {} bytes",
                    super::session_store::MAX_INSTRUCTION_VALUE_BYTES
                ),
            },
        );
    }
    match store.instruction_put(&session_id, &decoded_key, &input.value).await? {
        true => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        false => not_found(session_id),
    }
}

/// `DELETE .../instructions/entries/:key`: tombstone one entry.
async fn instruction_remove(session_id: String, key: &str, store: &Store) -> Reply {
    let decoded_key = js::decode_component(key).unwrap_or_else(|| key.to_owned());
    if !valid_instruction_key(&decoded_key) {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Params",
            "Expected a string matching the RegExp ^[a-z0-9][a-z0-9._-]*$\n  at [\"key\"]".into(),
        );
    }
    match store.instruction_remove(&session_id, &decoded_key).await? {
        true => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        false => not_found(session_id),
    }
}

fn busy_reply(session_id: &str) -> Reply {
    json(
        StatusCode::CONFLICT,
        opencode_api_types::SessionBusyError {
            tag: opencode_api_types::SessionBusyError::TAG.into(),
            session_id: session_id.to_owned(),
            message: format!("Session is busy: {session_id}"),
        },
    )
}

/// `POST /api/session/:sessionID/revert/stage`: stage a revert boundary.
async fn revert_stage(
    session_id: String,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    #[derive(Deserialize)]
    struct Input {
        #[serde(rename = "messageID")]
        message_id: SessionMessageID,
        #[serde(default, deserialize_with = "present")]
        #[allow(dead_code)]
        files: Option<bool>,
    }
    let input: Input = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    if coordinator.active().await.contains(&session_id) {
        return busy_reply(&session_id);
    }
    use super::session_store::RevertStage;
    // Real restore: capture the pre-revert tree, restore planned files from
    // their start trees, then diff original->now for the staged file list.
    let mut captured: Option<String> = None;
    let mut diff_files: Vec<opencode_api_types::FileDiffInfo> = Vec::new();
    if let Some(session) = store.get(&session_id).await? {
        let root = session.location.directory.0.clone();
        let project_id = session.project_id.0.clone();
        let plan = store.revert_plan(&session_id, &input.message_id.0).await?;
        if let Some(plan) = &plan {
            captured = session.revert.as_ref().and_then(|revert| revert.snapshot.clone().map(|id| id.0));
            if captured.is_none() {
                captured = super::snapshot::capture(&root, &project_id).await;
            }
            if input.files != Some(false) && !plan.is_empty() {
                super::snapshot::restore(&root, &project_id, plan).await?;
            }
            if let Some(original) = &captured {
                let now_tree = super::snapshot::capture(&root, &project_id).await.unwrap_or_else(|| original.clone());
                let paths: Vec<String> = plan.iter().map(|(file, _)| file.clone()).collect();
                diff_files = if input.files == Some(false) {
                    Vec::new()
                } else {
                    super::snapshot::diff(&root, &project_id, original, &now_tree, 2_147_483_647, Some(&paths)).await
                };
            }
        }
    }
    match store.revert_stage(&session_id, &input.message_id.0, captured, diff_files).await? {
        Some(RevertStage::Staged(revert)) => {
            event_bus::publish_revert_staged(bus, &session_id, &revert);
            data(revert)
        }
        Some(RevertStage::MissingMessage) => json(
            StatusCode::NOT_FOUND,
            MessageNotFoundError {
                tag: MessageNotFoundError::TAG.into(),
                session_id: session_id.clone(),
                message_id: input.message_id.0.clone(),
                message: format!("Message not found: {}", input.message_id.0),
            },
        ),
        None => not_found(session_id),
    }
}

/// `DELETE /api/session/:sessionID/revert`: clear a staged revert and wake.
async fn revert_clear(session_id: String, store: &Store, coordinator: &Coordinator, bus: &EventBus) -> Reply {
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    if coordinator.active().await.contains(&session_id) {
        return busy_reply(&session_id);
    }
    if let Some(session) = store.get(&session_id).await?
        && let Some(revert) = &session.revert
        && let Some(original) = &revert.snapshot
    {
        let files: Vec<(String, String)> = revert
            .files
            .as_ref()
            .map(|list| list.iter().map(|file| (file.file.clone(), original.0.clone())).collect())
            .unwrap_or_default();
        if !files.is_empty() {
            super::snapshot::restore(&session.location.directory.0, &session.project_id.0, &files).await?;
        }
    }
    match store.revert_clear(&session_id).await? {
        Some(true) => {
            event_bus::publish_revert_cleared(bus, &session_id);
            coordinator.wake(&session_id, Promotable::Steer).await;
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Some(false) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        None => not_found(session_id),
    }
}

/// `POST /api/session/:sessionID/revert/commit`: commit the staged revert.
async fn revert_commit(session_id: String, store: &Store, coordinator: &Coordinator, bus: &EventBus) -> Reply {
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    if coordinator.active().await.contains(&session_id) {
        return busy_reply(&session_id);
    }
    match store.revert_commit(&session_id).await? {
        Some(Some(to)) => {
            event_bus::publish_revert_committed(bus, &session_id, &to);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Some(None) | None => Ok((StatusCode::NO_CONTENT, Bytes::new())),
    }
}

fn model_limit(config: &serde_json::Value, model_ref: &ModelRef) -> i64 {
    config
        .get("providers")
        .and_then(|providers| providers.get(model_ref.provider_id.as_str()))
        .and_then(|provider| provider.get("models"))
        .and_then(|models| models.get(model_ref.id.as_str()))
        .and_then(|model| model.get("limit"))
        .and_then(|limit| limit.get("context"))
        .and_then(serde_json::Value::as_i64)
        .filter(|value| *value > 0)
        .unwrap_or(0)
}

/// `GET /api/experimental/session/:sessionID/context/usage`: active-epoch
/// occupancy scaffold (no provider-delta attribution yet: buckets/steps from
/// message text estimates only when no assistant step exists).
pub(super) async fn context_usage_info(
    session_id: &str,
    include_text: bool,
    top_items: usize,
    store: &Store,
    config: &serde_json::Value,
) -> error::Result<Option<opencode_api_types::SessionContextUsageInfo>> {
    let Some(usage_data) = store.context_usage_data(session_id).await? else { return Ok(None) };
    let model_ref = usage_data.last_model.clone().or_else(|| usage_data.session_model.clone());
    let (estimated_system, estimated_tools) = estimated_prompt_parts(config, include_text);
    let items = super::context_usage::project_messages(&usage_data.messages);
    let has_measured_step =
        items.iter().any(|item| matches!(item, super::context_usage::EpochItem::Step(step) if step.prompt > 0));
    let live = if has_measured_step { live_prompt_parts(session_id, include_text) } else { None };
    let (system, tools, source) = match &live {
        Some((live_system, live_tools)) => {
            (live_system.clone(), live_tools.clone(), opencode_api_types::SessionContextUsagePromptSource::Live)
        }
        None => {
            (estimated_system, estimated_tools.clone(), opencode_api_types::SessionContextUsagePromptSource::Estimated)
        }
    };
    let attr = super::context_usage::attribute_epoch(&items, &system, &tools, top_items);
    let limit = match (&usage_data.last_model, &usage_data.last_usage) {
        (Some(reference), Some(_)) => model_limit(config, reference),
        _ => 0,
    };
    let (last_output, last_reasoning) =
        attr.last_step.as_ref().map(|step| (step.output, step.reasoning)).unwrap_or((0, 0));
    let measured = attr.last_step.as_ref().map(|step| step.prompt).unwrap_or(0);
    Ok(Some(opencode_api_types::SessionContextUsageInfo {
        session_id: session_id.to_owned().into(),
        through_seq: usage_data.through_seq.max(0),
        compacted: usage_data.compaction_count > 0,
        compaction_count: usage_data.compaction_count,
        estimated_total: attr.estimated_total,
        window: opencode_api_types::SessionContextUsageWindow {
            measured,
            limit,
            compaction_trigger: None,
            reserve: None,
            last_output,
            last_reasoning,
            model: model_ref,
        },
        cache: attr.cache,
        media: attr.media,
        prompt: opencode_api_types::SessionContextUsagePrompt { source, system, tools },
        buckets: attr.buckets,
        steps: attr.steps,
    }))
}

async fn context_usage(session_id: String, query: Option<&str>, store: &Store, config: &serde_json::Value) -> Reply {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if let Some(raw) = params.iter().find(|(key, _)| key == "topItems").map(|(_, value)| value.clone())
        && !matches!(raw.parse::<i64>(), Ok(value) if (1..=50).contains(&value))
    {
        return invalid(
            StatusCode::BAD_REQUEST,
            "Query",
            "Expected an integer between 1 and 50\n  at [\"topItems\"]".into(),
        );
    }
    let include_text = params.iter().any(|(key, value)| key == "includeText" && value == "true");
    let top_items = params
        .iter()
        .find(|(key, _)| key == "topItems")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(12)
        .clamp(1, 50);
    match context_usage_info(&session_id, include_text, top_items, store, config).await? {
        Some(info) => data(info),
        None => not_found(session_id),
    }
}

fn estimated_prompt_parts(
    config: &serde_json::Value,
    include_text: bool,
) -> (Vec<opencode_api_types::SessionContextUsagePromptPart>, Vec<opencode_api_types::SessionContextUsagePromptPart>) {
    let _ = config;
    // The preview runner sends its tools directly (no Code Mode catalog) and no
    // system message, so the estimated prompt carries no system slices; tool
    // definitions are the runner's tool schemas.
    let tools = super::runner::preview_tool_parts(include_text);
    (Vec::new(), tools)
}

/// Live selection for a session after a measured step: the system slices and
/// tool definitions the runner actually sent (captured at request build).
fn live_prompt_parts(
    session_id: &str,
    include_text: bool,
) -> Option<(
    Vec<opencode_api_types::SessionContextUsagePromptPart>,
    Vec<opencode_api_types::SessionContextUsagePromptPart>,
)> {
    let tools = super::runner::live_tool_parts(session_id)?;
    let system = super::runner::live_system_slices(session_id)
        .unwrap_or_default()
        .into_iter()
        .map(|(label, source, text)| {
            let chars = text.chars().count() as i64;
            opencode_api_types::SessionContextUsagePromptPart {
                label,
                source: source.clone(),
                chars,
                tokens: super::context_usage::estimate_tokens(
                    chars as usize,
                    super::context_usage::prompt_chars_per_token(&source),
                ),
                text: include_text.then_some(text),
            }
        })
        .collect();
    Some((system, tools))
}

/// `GET /api/experimental/session/:sessionID/context/raw`: wire-ordered index.
async fn context_raw(session_id: String, query: Option<&str>, store: &Store, config: &serde_json::Value) -> Reply {
    let include_prompt = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .any(|(key, value)| key == "includePrompt" && value == "true");
    let Some(usage_data) = store.context_usage_data(&session_id).await? else { return not_found(session_id) };
    let model_ref = usage_data.last_model.clone().or_else(|| usage_data.session_model.clone());
    let (estimated_system, estimated_tools) = estimated_prompt_parts(config, include_prompt);
    let items = super::context_usage::project_messages(&usage_data.messages);
    let measured_prompt = items
        .iter()
        .rev()
        .find_map(|item| match item {
            super::context_usage::EpochItem::Step(step) => Some(step.prompt),
            _ => None,
        })
        .unwrap_or(0);
    let (system, tools, source) = match live_prompt_parts(&session_id, include_prompt) {
        Some((live_system, live_tools)) if measured_prompt > 0 => {
            (live_system, live_tools, opencode_api_types::SessionContextUsagePromptSource::Live)
        }
        _ => (estimated_system, estimated_tools, opencode_api_types::SessionContextUsagePromptSource::Estimated),
    };
    let parts = super::context_usage::build_raw_parts(&system, &tools, &items, include_prompt);
    let info = opencode_api_types::SessionContextUsageRawInfo {
        session_id: session_id.clone().into(),
        through_seq: usage_data.through_seq.max(0),
        source,
        model: model_ref,
        measured_prompt,
        parts,
    };
    data(info)
}

fn permission_missing(request_id: &str) -> Reply {
    json(
        StatusCode::NOT_FOUND,
        opencode_api_types::PermissionNotFoundError {
            tag: opencode_api_types::PermissionNotFoundError::TAG.into(),
            request_id: request_id.to_owned(),
            message: format!("Permission request not found: {request_id}"),
        },
    )
}

/// `POST /api/session/:sessionID/permission`: evaluate and maybe register.
async fn permission_create(
    session_id: String,
    body: Incoming,
    store: &Store,
    config: &serde_json::Value,
    bus: &EventBus,
) -> Reply {
    let input = match super::permission::decode_ask(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(StatusCode::BAD_REQUEST, "Payload", reason),
    };
    if input.action.is_empty() {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Missing required field: action".into());
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let root = session_root(&session);
    match super::permission::ask(&session_id, &input, store, config, &root, bus).await? {
        Ok((id, effect, _message)) => data(opencode_api_types::PermissionCreateOutput { id: id.into(), effect }),
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/session/:sessionID/permission/:requestID/reply`
async fn permission_reply(
    session_id: String,
    request_id: &str,
    body: Incoming,
    store: &Store,
    config: &serde_json::Value,
    bus: &EventBus,
) -> Reply {
    #[derive(Deserialize)]
    struct Input {
        decision: String,
        #[serde(default)]
        #[allow(dead_code)]
        message: Option<String>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(reason) => return invalid(StatusCode::BAD_REQUEST, "Payload", reason.to_string()),
    };
    if !matches!(input.decision.as_str(), "once" | "always" | "reject") {
        return invalid(StatusCode::BAD_REQUEST, "Payload", format!("Invalid decision: {}", input.decision));
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let root = session_root(&session);
    match super::permission::reply(&session_id, request_id, &input.decision, store, config, &root, bus).await? {
        Some(reply) => Ok(reply),
        None => Ok((StatusCode::NO_CONTENT, Bytes::new())),
    }
}

fn session_root(session: &SessionInfo) -> String {
    session.location.directory.0.clone()
}

fn day_key(epoch_ms: f64, offset_minutes: i64) -> String {
    let shifted = epoch_ms as i64 + offset_minutes * 60_000;
    let days = shifted.div_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn day_ordinal(date: &str) -> i64 {
    let mut parts = date.split('-');
    let year: i64 = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    let month: i64 = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    let day: i64 = parts.next().and_then(|value| value.parse().ok()).unwrap_or(0);
    days_from_civil(year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = sorted.len() / 2;
    Some(if sorted.len().is_multiple_of(2) { (sorted[middle - 1] + sorted[middle]) / 2.0 } else { sorted[middle] })
}

/// `GET /api/experimental/session/stats`: aggregate activity/usage/tools.
async fn session_stats(query: Option<&str>, store: &Store) -> Reply {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |key: &str| params.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone());
    let parse_ms = |key: &str| -> Result<Option<f64>, String> {
        match get(key) {
            None => Ok(None),
            Some(value) => value.parse::<f64>().map(Some).map_err(|_| format!("Invalid {key} value: {value}")),
        }
    };
    let from_input = match parse_ms("from") {
        Ok(value) => value,
        Err(message) => return invalid(StatusCode::BAD_REQUEST, "Query", message),
    };
    let to_input = match parse_ms("to") {
        Ok(value) => value,
        Err(message) => return invalid(StatusCode::BAD_REQUEST, "Query", message),
    };
    let project = get("project").filter(|value| !value.is_empty());
    let timezone = get("timezone").filter(|value| !value.is_empty()).unwrap_or_else(|| "UTC".into());
    let offset_minutes: i64 = match timezone.as_str() {
        "UTC" | "Etc/UTC" | "GMT" => 0,
        other => match tz_offset_minutes(other) {
            Some(offset) => offset,
            None => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!("Invalid time zone: {other}"),
                        kind: None,
                        field: None,
                    },
                );
            }
        },
    };
    let tools_mode = get("tools").filter(|value| !value.is_empty()).unwrap_or_else(|| "summary".into());
    if !matches!(tools_mode.as_str(), "none" | "summary" | "detail") {
        return invalid(StatusCode::BAD_REQUEST, "Query", format!("Invalid tools mode: {tools_mode}"));
    }
    let to = to_input.unwrap_or_else(|| opencode_util::time::now_ms() as f64);
    if let Some(from) = from_input
        && from >= to
    {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Stats range must end after it starts".into(),
                kind: None,
                field: None,
            },
        );
    }
    let from = match from_input {
        Some(from) => from,
        None => store.stats_min_time(project.as_deref(), to).await?.unwrap_or(to),
    };
    let rows = store.stats_rows(project.as_deref(), from, to).await?;
    let mut sessions = std::collections::HashSet::new();
    let mut subagents = std::collections::HashSet::new();
    let mut prompts: i64 = 0;
    let mut steps: i64 = 0;
    let mut tokens = opencode_api_types::TokenUsageInfo::default();
    let mut cost: f64 = 0.0;
    let mut activity: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let mut models: indexmap::IndexMap<
        String,
        (opencode_api_types::ModelRef, i64, opencode_api_types::TokenUsageInfo, f64),
    > = indexmap::IndexMap::new();
    for row in &rows {
        if row.parent_id.is_none() {
            sessions.insert(row.session_id.clone());
        } else {
            subagents.insert(row.session_id.clone());
        }
        if row.is_user {
            if row.parent_id.is_none() {
                prompts += 1;
            }
            continue;
        }
        steps += 1;
        add_tokens(&mut tokens, row.input, row.output, row.reasoning, row.cache_read, row.cache_write);
        cost += row.cost;
        *activity.entry(day_key(row.time_created, offset_minutes)).or_insert(0) += 1;
        if let (Some(provider_id), Some(model_id)) = (&row.provider_id, &row.model_id) {
            let key = format!("{provider_id}/{model_id}#{}", row.variant.as_deref().unwrap_or(""));
            let entry = models.entry(key).or_insert_with(|| {
                (
                    opencode_api_types::ModelRef {
                        provider_id: provider_id.clone().into(),
                        id: model_id.clone(),
                        variant: row.variant.clone(),
                    },
                    0,
                    opencode_api_types::TokenUsageInfo::default(),
                    0.0,
                )
            });
            entry.1 += 1;
            add_tokens(&mut entry.2, row.input, row.output, row.reasoning, row.cache_read, row.cache_write);
            entry.3 += row.cost;
        }
    }
    let mut tool_totals = opencode_api_types::SessionStatsToolTotals::default();
    let mut tool_usage: indexmap::IndexMap<String, (i64, i64, i64, i64, Vec<f64>)> = indexmap::IndexMap::new();
    if tools_mode != "none" {
        let tool_rows = store.stats_tool_rows(project.as_deref(), from, to).await?;
        for row in &tool_rows {
            add_tool_status(&mut tool_totals, row.status.as_deref());
            if tools_mode == "detail"
                && let Some(name) = &row.name
            {
                let entry = tool_usage.entry(name.clone()).or_insert((0, 0, 0, 0, Vec::new()));
                entry.0 += 1;
                match row.status.as_deref() {
                    Some("completed") => entry.1 += 1,
                    Some("error") => entry.2 += 1,
                    _ => entry.3 += 1,
                }
                if let Some(duration) = row.duration {
                    entry.4.push(duration);
                }
            }
        }
    }
    let (mut model_list, activities) = {
        let mut list: Vec<opencode_api_types::SessionStatsModelUsage> = models
            .into_values()
            .map(|(model, steps, tokens, cost)| opencode_api_types::SessionStatsModelUsage {
                model,
                steps,
                tokens,
                cost,
            })
            .collect();
        list.sort_by(|a, b| {
            token_total(&b.tokens).partial_cmp(&token_total(&a.tokens)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let acts: Vec<opencode_api_types::SessionStatsActivity> = activity
            .iter()
            .map(|(date, steps)| opencode_api_types::SessionStatsActivity { date: date.clone(), steps: *steps })
            .collect();
        (list, acts)
    };
    let days: Vec<String> = activities.iter().map(|item| item.date.clone()).collect();
    let streak = longest_streak(&days);
    let tools = match tools_mode.as_str() {
        "none" => opencode_api_types::SessionStatsTools::None(opencode_api_types::SessionStatsToolsNone::default()),
        "detail" => {
            let mut usage: Vec<opencode_api_types::SessionStatsToolUsage> = tool_usage
                .into_iter()
                .map(|(name, (calls, succeeded, failed, unfinished, durations))| {
                    opencode_api_types::SessionStatsToolUsage {
                        name,
                        calls,
                        succeeded,
                        failed,
                        unfinished,
                        duration_p50: median(&durations),
                    }
                })
                .collect();
            usage.sort_by_key(|usage| std::cmp::Reverse(usage.calls));
            opencode_api_types::SessionStatsTools::Detail(opencode_api_types::SessionStatsToolsDetail {
                mode: Default::default(),
                totals: tool_totals,
                usage,
            })
        }
        _ => opencode_api_types::SessionStatsTools::Summary(opencode_api_types::SessionStatsToolsSummary {
            mode: Default::default(),
            totals: tool_totals,
        }),
    };
    let _ = &mut model_list;
    data(opencode_api_types::SessionStatsInfo {
        range: opencode_api_types::SessionStatsInfoRange { from, to },
        sessions: sessions.len() as i64,
        subagents: subagents.len() as i64,
        prompts,
        steps,
        tokens,
        cost,
        tools,
        active_days: activities.len() as i64,
        streak,
        activity: activities,
        models: model_list,
    })
}

fn add_tokens(
    target: &mut opencode_api_types::TokenUsageInfo,
    input: f64,
    output: f64,
    reasoning: f64,
    read: f64,
    write: f64,
) {
    target.input += input;
    target.output += output;
    target.reasoning += reasoning;
    target.cache.read += read;
    target.cache.write += write;
}

fn token_total(tokens: &opencode_api_types::TokenUsageInfo) -> f64 {
    tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write
}

fn add_tool_status(totals: &mut opencode_api_types::SessionStatsToolTotals, status: Option<&str>) {
    totals.calls += 1;
    match status {
        Some("completed") => totals.succeeded += 1,
        Some("error") => totals.failed += 1,
        _ => totals.unfinished += 1,
    }
}

fn longest_streak(days: &[String]) -> i64 {
    let mut current: i64 = 0;
    let mut longest: i64 = 0;
    let mut previous: Option<i64> = None;
    for day in days {
        let ordinal = day_ordinal(day);
        current = if previous.is_some_and(|prev| ordinal - prev == 1) { current + 1 } else { 1 };
        longest = longest.max(current);
        previous = Some(ordinal);
    }
    longest
}

/// Fixed-offset zone lookup for the common IANA names (full tzdata is a later
/// slice; UTC is exact, others use the standard offset without DST).
fn tz_offset_minutes(name: &str) -> Option<i64> {
    // `TZ` database via libc is out of scope here; accept only fixed names.
    match name {
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" => Some(0),
        _ => None,
    }
}

#[derive(Deserialize)]
struct SwitchAgentInput {
    agent: AgentID,
}

#[derive(Deserialize)]
struct SwitchModelInput {
    model: ModelRef,
}

#[derive(Deserialize)]
struct UpdateInput {
    #[serde(default, deserialize_with = "present")]
    title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    metadata: Option<SessionMetadata>,
    #[serde(default, deserialize_with = "present")]
    permissions: Option<PermissionRuleset>,
    #[serde(default, deserialize_with = "present")]
    archived: Option<bool>,
}

/// `POST /api/session/:sessionID/agent`: switch the agent from the next call on.
/// Re-selecting the current agent (stored, or the last assistant step's) is a no-op.
async fn switch_agent(session_id: String, body: Incoming, store: &Store, bus: &EventBus) -> Reply {
    let input: SwitchAgentInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let current = match &session.agent {
        Some(agent) => Some(agent.clone()),
        None => match store.last_assistant_agent(&session_id).await? {
            Some(Some(agent)) => Some(agent),
            _ => None,
        },
    };
    if current.as_ref() == Some(&input.agent) {
        return Ok((StatusCode::NO_CONTENT, Bytes::new()));
    }
    let previous = session.agent.clone();
    match store
        .update_session(
            &session_id,
            super::session_store::SessionPatch { agent: Some(input.agent.clone()), ..Default::default() },
        )
        .await?
    {
        Some(_) => {
            event_bus::publish_agent_selected(bus, &session_id, input.agent, previous);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        None => not_found(session_id),
    }
}

/// `POST /api/session/:sessionID/model`: switch the model from the next call on.
/// Re-selecting the current model (variant defaulting to `"default"`) is a no-op.
async fn switch_model(session_id: String, body: Incoming, store: &Store, bus: &EventBus) -> Reply {
    let input: SwitchModelInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    fn variant_of(model: &ModelRef) -> &str {
        model.variant.as_deref().filter(|variant| !variant.is_empty()).unwrap_or("default")
    }
    if let Some(current) = &session.model
        && current.provider_id == input.model.provider_id
        && current.id == input.model.id
        && variant_of(current) == variant_of(&input.model)
    {
        return Ok((StatusCode::NO_CONTENT, Bytes::new()));
    }
    let previous = session.model.clone();
    match store
        .update_session(
            &session_id,
            super::session_store::SessionPatch { model: Some(input.model.clone()), ..Default::default() },
        )
        .await?
    {
        Some(_) => {
            event_bus::publish_model_selected(bus, &session_id, input.model, previous);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        None => not_found(session_id),
    }
}

/// `PATCH /api/session/:sessionID`: apply present mutable fields in TS order
/// (title, metadata, permissions, archived). An empty title regenerates via
/// `SessionTitle.generate` (best-effort: TS swallows generation failures).
async fn update_session(
    session_id: String,
    body: Incoming,
    store: &Store,
    bus: &EventBus,
    ai_client: &opencode_ai::Client,
    config: &serde_json::Value,
) -> Reply {
    let input: UpdateInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    if let Some(title) = &input.title {
        if title.is_empty() {
            // TS: empty title regenerates (best-effort, never errors the PATCH).
            let _ = super::runner::generate_title(store, ai_client, config, &session_id, bus).await;
        } else {
            match store
                .update_session(
                    &session_id,
                    super::session_store::SessionPatch { title: Some(title.clone()), ..Default::default() },
                )
                .await?
            {
                Some(_) => event_bus::publish_renamed(bus, &session_id, title),
                None => return not_found(session_id),
            }
        }
    }
    if let Some(metadata) = &input.metadata {
        match store
            .update_session(
                &session_id,
                super::session_store::SessionPatch { metadata: Some(metadata.clone()), ..Default::default() },
            )
            .await?
        {
            Some(_) => event_bus::publish_metadata_updated(bus, &session_id, metadata.clone()),
            None => return not_found(session_id),
        }
    }
    if let Some(permissions) = &input.permissions {
        match store
            .update_session(
                &session_id,
                super::session_store::SessionPatch { permissions: Some(permissions.clone()), ..Default::default() },
            )
            .await?
        {
            Some(_) => event_bus::publish_permissions_updated(bus, &session_id, permissions.clone()),
            None => return not_found(session_id),
        }
    }
    if let Some(archived) = input.archived {
        let current = store.get(&session_id).await?;
        let already = current.as_ref().is_some_and(|session| session.time.archived.is_some());
        if already != archived {
            match store
                .update_session(
                    &session_id,
                    super::session_store::SessionPatch { archived: Some(archived), ..Default::default() },
                )
                .await?
            {
                Some(_) => event_bus::publish_archived(bus, &session_id, archived),
                None => return not_found(session_id),
            }
        }
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

#[derive(Deserialize)]
struct GenerateInput {
    prompt: String,
}

/// `POST /api/session/:sessionID/generate`: transient generation from current context
/// without mutating history. Missing sessions are 404; model failures are 503
/// (`service: "session generation"`), like TS.
async fn generate(
    session_id: String,
    body: Incoming,
    store: &Store,
    ai_client: &opencode_ai::Client,
    config: &serde_json::Value,
    bus: &EventBus,
) -> Reply {
    let input: GenerateInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if store.get(&session_id).await?.is_none() {
        return not_found(session_id);
    }
    match super::runner::generate(store, ai_client, config, &session_id, &input.prompt, bus).await {
        Ok((text, tokens, cost)) => data(opencode_api_types::SessionGenerateOutput { text, tokens, cost }),
        Err(message) => json(
            StatusCode::SERVICE_UNAVAILABLE,
            opencode_api_types::ServiceUnavailableError {
                tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                message,
                service: Some("session generation".into()),
            },
        ),
    }
}

#[derive(Deserialize)]
struct SyntheticInput {
    #[serde(default, deserialize_with = "present")]
    id: Option<SessionMessageID>,
    text: String,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    metadata: Option<SessionMetadata>,
    #[serde(default, deserialize_with = "present")]
    delivery: Option<SessionInboxDelivery>,
    #[serde(default, deserialize_with = "present")]
    resume: Option<bool>,
}

/// `POST /api/session/:sessionID/synthetic`: admit a synthetic inbox item. Same-session
/// retries by id return the stored item; cross-session or delivered reuse is a 409
/// (`Synthetic input ID conflicts with an existing durable record: <id>`). Wakes unless
/// `resume:false` or the session has a staged revert, like TS `SessionSynthetic`.
async fn synthetic(
    session_id: String,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: SyntheticInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if input.id.as_ref().is_some_and(|id| !id.0.starts_with("msg_")) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected a message ID starting with msg_".into());
    }
    if matches!(input.delivery.as_ref(), Some(SessionInboxDelivery::Unknown(_))) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let item_id = input.id.clone().unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()).into());
    let item = opencode_api_types::SessionInboxSynthetic {
        id: item_id.clone(),
        session_id: session.id.clone(),
        time: Default::default(),
        r#type: tag::Synthetic,
        payload: opencode_api_types::SessionInboxSyntheticPayload {
            text: input.text,
            description: input.description,
            metadata: input.metadata,
        },
        delivery: input.delivery.clone().unwrap_or(SessionInboxDelivery::Steer),
    };
    match store.admit_synthetic(item).await? {
        Ok(admitted) => {
            event_bus::publish_inbox_enqueued(
                bus,
                &session_id,
                &admitted.id.0,
                opencode_api_types::SessionInboxItem::Synthetic(opencode_api_types::SessionInboxItemSynthetic {
                    r#type: tag::Synthetic,
                    payload: admitted.payload.clone(),
                    delivery: admitted.delivery.clone(),
                }),
            );
            if input.resume != Some(false) && session.revert.is_none() {
                let scope = match admitted.delivery {
                    SessionInboxDelivery::Queue => Promotable::Input,
                    _ => Promotable::Steer,
                };
                coordinator.wake(&session_id, scope).await;
            }
            data(admitted)
        }
        Err(Rejection::Missing) => not_found(session_id),
        Err(Rejection::Conflict) => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Synthetic input ID conflicts with an existing durable record: {}", item_id.0),
                resource: Some(item_id.0.clone()),
            },
        ),
    }
}

#[derive(Deserialize)]
struct ShellInput {
    #[serde(default, deserialize_with = "present")]
    id: Option<SessionMessageID>,
    command: String,
}

/// `POST /api/session/:sessionID/shell`: run one shell command in the session's
/// working directory (foreground, no daemon/background), persist the shell message plus
/// the synthetic user notification (TS `ShellResult.userNotification`), and publish
/// `session.shell.started`/`ended`. Unknown ids by caller default to a fresh message id.
async fn shell(session_id: String, body: Incoming, store: &Store, bus: &EventBus) -> Reply {
    let input: ShellInput = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if input.id.as_ref().is_some_and(|id| !id.0.starts_with("msg_")) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected a message ID starting with msg_".into());
    }
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let root = session.location.directory.0.clone();
    let message_id = input.id.clone().unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()).into());
    let shell_id = format!("sh_{}", opencode_api::id::ascending());
    let started = opencode_util::time::now_ms() as f64;
    let shell_name = shell_program_name();
    let mut cmd = shell_command(root.as_str());
    let spawn_result = cmd.current_dir(&root).arg(&input.command).output().await;
    let output = match spawn_result {
        Ok(output) => output,
        Err(error) => {
            // TS records a synthetic failure notice then surfaces ShellStartError as 503.
            let notice = opencode_api_types::SessionInboxSynthetic {
                id: format!("msg_{}", opencode_api::id::ascending()).into(),
                session_id: session.id.clone(),
                time: Default::default(),
                r#type: tag::Synthetic,
                payload: opencode_api_types::SessionInboxSyntheticPayload {
                    text: format!("User shell command failed to start:\n{}\n\n{error}", input.command),
                    description: Some(input.command.clone()),
                    metadata: Some(
                        [
                            ("source".to_owned(), serde_json::json!("shell")),
                            ("state".to_owned(), serde_json::json!("error")),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                },
                delivery: SessionInboxDelivery::Steer,
            };
            let _ = store.admit_synthetic(notice).await;
            return json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message: error.to_string(),
                    service: Some("shell".into()),
                },
            );
        }
    };
    let completed = opencode_util::time::now_ms() as f64;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    let exit_code = output.status.code();
    let signal = signal_name(&output.status);
    let shell_output = opencode_api_types::SessionMessageShellOutput {
        output: combined.clone(),
        cursor: combined.len() as i64,
        size: combined.len() as i64,
        truncated: false,
    };
    let info = opencode_api_types::ShellInfo {
        id: shell_id.clone().into(),
        status: if exit_code.is_some() {
            opencode_api_types::SessionMessageShellStatus::Exited
        } else {
            opencode_api_types::SessionMessageShellStatus::Killed
        },
        command: input.command.clone(),
        cwd: root.clone(),
        shell: shell_name.clone(),
        file: String::new(),
        pid: None,
        exit: exit_code.map(|code| code as f64),
        signal: signal.clone(),
        metadata: Default::default(),
        time: opencode_api_types::ShellInfoTime { started, completed: Some(completed) },
    };
    event_bus::publish_shell_started(bus, &session_id, &info);
    let shell_message = opencode_api_types::SessionMessageShell {
        id: message_id.clone(),
        metadata: None,
        time: opencode_api_types::SessionMessageShellTime { created: started, completed: Some(completed) },
        r#type: tag::Shell,
        shell_id: shell_id.clone().into(),
        command: input.command.clone(),
        status: info.status.clone(),
        exit: exit_code.map(|code| opencode_api_types::SessionMessageShellExit::Number(code as f64)),
        output: Some(shell_output.clone()),
    };
    let _ = store.append_message(&session_id, opencode_api_types::SessionMessageInfo::Shell(shell_message)).await?;
    event_bus::publish_shell_ended(bus, &session_id, &info, &shell_output);
    let notice = shell_user_notification(&input.command, &shell_id, &combined, exit_code, &signal);
    let mut metadata = indexmap::IndexMap::new();
    metadata.insert("source".to_owned(), serde_json::json!("shell"));
    metadata.insert("shellID".to_owned(), serde_json::json!(shell_id));
    metadata.insert("state".to_owned(), serde_json::json!("completed"));
    metadata.insert("truncated".to_owned(), serde_json::json!(false));
    if let Some(code) = exit_code {
        metadata.insert("exit".to_owned(), serde_json::json!(code));
    }
    if let Some(signal) = &signal {
        metadata.insert("signal".to_owned(), serde_json::json!(signal));
    }
    let synthetic = opencode_api_types::SessionInboxSynthetic {
        id: format!("msg_{}", opencode_api::id::ascending()).into(),
        session_id: session.id.clone(),
        time: Default::default(),
        r#type: tag::Synthetic,
        payload: opencode_api_types::SessionInboxSyntheticPayload {
            text: notice,
            description: Some(input.command.clone()),
            metadata: Some(metadata),
        },
        delivery: SessionInboxDelivery::Steer,
    };
    match store.admit_synthetic(synthetic).await? {
        Ok(_) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        Err(Rejection::Missing) => not_found(session_id),
        Err(Rejection::Conflict) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
    }
}

/// TS `ShellResult.userNotification` for a completed foreground command.
fn shell_user_notification(
    command: &str,
    shell_id: &str,
    output: &str,
    exit: Option<i32>,
    signal: &Option<String>,
) -> String {
    let body = if output.is_empty() {
        if exit == Some(0) { "(no output, exit code 0)".to_owned() } else { "(no output)".to_owned() }
    } else {
        output.to_owned()
    };
    let status = match exit {
        Some(0) => None,
        Some(code) => Some(format!("Exit code: {code}")),
        None => match signal {
            Some(name) => Some(format!("Exit code: {} ({name})", 128 + signal_number(name))),
            None => Some("Exit code: unknown".to_owned()),
        },
    };
    let text =
        [body, status.unwrap_or_default()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n");
    format!(
        "The following shell command was executed by the user:\n<background-result kind=\"shell\" id=\"{shell_id}\" state=\"completed\" command=\"{command}\">\n{text}\n</background-result>"
    )
}

fn signal_number(name: &str) -> i32 {
    match name {
        "SIGHUP" => 1,
        "SIGINT" => 2,
        "SIGQUIT" => 3,
        "SIGKILL" => 9,
        "SIGTERM" => 15,
        _ => 1,
    }
}

#[cfg(unix)]
fn shell_program_name() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned())
}

#[cfg(not(unix))]
fn shell_program_name() -> String {
    "cmd".to_owned()
}

#[cfg(unix)]
fn shell_command(_root: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c");
    cmd
}

#[cfg(not(unix))]
fn shell_command(_root: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("cmd");
    cmd.arg("/C");
    cmd
}

#[cfg(unix)]
fn signal_name(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(|signal| format!("SIG{signal}"))
}

#[cfg(not(unix))]
fn signal_name(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

#[derive(Deserialize)]
struct Prompt {
    #[serde(default, deserialize_with = "present")]
    id: Option<SessionMessageID>,
    text: String,
    #[serde(default, deserialize_with = "present")]
    resume: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    delivery: Option<SessionInboxDelivery>,
    #[serde(default, deserialize_with = "present")]
    metadata: Option<SessionMetadata>,
    #[serde(default, deserialize_with = "present")]
    files: Option<Vec<PromptInputFileAttachment>>,
    #[serde(default, deserialize_with = "present")]
    agents: Option<Vec<PromptAgentAttachment>>,
    #[serde(default, deserialize_with = "present")]
    skills: Option<Vec<opencode_api_types::PromptInputSkillAttachment>>,
}

async fn prompt(session_id: String, body: Incoming, store: &Store, coordinator: &Coordinator, bus: &EventBus) -> Reply {
    let input: Prompt = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if input.id.as_ref().is_some_and(|id| !id.0.starts_with("msg_")) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected a message ID starting with msg_".into());
    }
    if matches!(input.delivery.as_ref(), Some(SessionInboxDelivery::Unknown(_))) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    let resume = input.resume != Some(false);
    // Skills are resolved below (after the session loads); agents pass through as-is.
    let Some(session) = store.get(&session_id).await? else { return not_found(session_id) };
    let skills = match &input.skills {
        Some(requested) if !requested.is_empty() => match resolve_skill_attachments(requested) {
            Ok(skills) => Some(skills),
            Err(reply) => return reply,
        },
        _ => None,
    };
    let files = match &input.files {
        Some(inputs) => match materialize_attachments(inputs, &session.location.directory.0, store).await {
            Ok(files) => {
                register_attachment_blobs(store, &session_id, &files).await;
                Some(files)
            }
            Err(reply) => return reply,
        },
        None => None,
    };

    let (location, root) = location::from_directory(Some(&session.location.directory.0))?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("prompt location", location, error);
    }
    let id = input.id.unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()).into());
    let wake_session = session.id.clone();
    let item = SessionInboxUser {
        id: id.clone(),
        session_id: session.id,
        time: Default::default(),
        r#type: tag::User,
        payload: SessionInboxUserPayload {
            text: input.text,
            files,
            agents: input.agents,
            skills,
            metadata: input.metadata,
        },
        delivery: input.delivery.unwrap_or(SessionInboxDelivery::Steer),
    };
    let delivery = item.delivery.clone();
    match store.admit(item.clone()).await? {
        Ok(item) => {
            event_bus::publish_inbox_enqueued(
                bus,
                &wake_session.0,
                &item.id.0,
                event_bus::user_inbox_item(item.payload.clone(), item.delivery.clone()),
            );
            if resume {
                // Admission first (durable), then the doorbell: the wake starts an execution
                // that delivers this item, mirroring `Session.prompt` in TypeScript.
                let scope = match delivery {
                    SessionInboxDelivery::Queue => Promotable::Input,
                    _ => Promotable::Steer,
                };
                coordinator.wake(&wake_session.0, scope).await;
            }
            data(item)
        }
        Err(Rejection::Missing) => not_found(session_id),
        Err(Rejection::Conflict) => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Prompt message ID conflicts with an existing durable record: {}", id.0),
                resource: Some(id.0),
            },
        ),
    }
}

/// `POST /api/session/:sessionID/interrupt` — TS returns the bare success schema (no `data`
/// wrapper). Unknown sessions are a 404 before any coordinator state is touched; idle sessions
/// report `interrupted: false`. `resume=true` claims a steer successor at settle.
async fn interrupt(id: String, query: Option<&str>, store: &Store, coordinator: &Coordinator) -> Reply {
    let resume = match resume_query(query) {
        Ok(value) => value,
        Err(message) => return invalid(StatusCode::BAD_REQUEST, "Query", message),
    };
    if store.get(&id).await?.is_none() {
        return not_found(id);
    }
    let interrupted = coordinator.interrupt(&id, resume).await;
    json(StatusCode::OK, SessionInterruptResponse { interrupted })
}

/// Parse the optional `resume` boolean query (`BooleanFromString` in TS). Absent is false;
/// anything other than `true`/`false` (or a duplicate) is a 400, like the TS query decoder.
fn resume_query(query: Option<&str>) -> Result<bool, String> {
    let mut found: Option<String> = None;
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        if key == "resume" {
            if found.is_some() {
                return Err("Duplicate resume query parameter".into());
            }
            found = Some(value.into_owned());
        }
    }
    match found.as_deref() {
        None => Ok(false),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(format!("Invalid resume value: {other}")),
    }
}

// Omitted fields are optional; an explicit JSON null is not an omitted field.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

async fn decode<T: DeserializeOwned>(body: Incoming) -> Result<T, (StatusCode, String)> {
    // Admission is text-only; bound memory used before decoding an authenticated request.
    let bytes = Limited::new(body, 1024 * 1024).collect().await.map_err(|error| {
        if error.is::<LengthLimitError>() {
            return (StatusCode::PAYLOAD_TOO_LARGE, "Request body exceeds 1 MiB".into());
        }
        (StatusCode::BAD_REQUEST, "Failed to read JSON request body".into())
    })?;
    serde_json::from_slice(&bytes.to_bytes())
        .map_err(|error| (StatusCode::BAD_REQUEST, format!("Invalid JSON payload: {error}")))
}

/// TS `wantsMediaRefs`: the `x-opencode-capabilities` header selects the
/// media-refs read (`experimental-media-uri`, case-insensitive, comma-split).
fn wants_media_refs(headers: &hyper::HeaderMap) -> bool {
    headers
        .get("x-opencode-capabilities")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|token| token.trim().eq_ignore_ascii_case("experimental-media-uri")))
}

fn data(value: impl Serialize) -> Reply {
    #[derive(Serialize)]
    struct Data<T> {
        data: T,
    }
    json(StatusCode::OK, Data { data: value })
}

fn not_found(id: String) -> Reply {
    json(
        StatusCode::NOT_FOUND,
        SessionNotFoundError {
            tag: SessionNotFoundError::TAG.into(),
            message: format!("Session not found: {id}"),
            session_id: id,
        },
    )
}

fn invalid(status: StatusCode, kind: &str, message: String) -> Reply {
    json(
        status,
        InvalidRequestError { tag: InvalidRequestError::TAG.into(), kind: Some(kind.into()), message, field: None },
    )
}

/// TS attachment MIME resolution: sniffed type wins; an unrecognized payload
/// falls back to the declared type (unless octet-stream/image/pdf/textual —
/// TS's `fallbackMime` exclusions), else `application/octet-stream`.
fn attachment_mime(bytes: &[u8], declared: &str, name: Option<&str>) -> String {
    if let Some(detected) = opencode_ai::detect_media_type(bytes) {
        return detected.to_owned();
    }
    let ext_mime = name.and_then(|name| {
        let ext = name.rsplit('.').next().filter(|ext| *ext != name)?;
        match ext.to_ascii_lowercase().as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            "pdf" => Some("application/pdf"),
            "txt" | "md" => Some("text/plain"),
            "mp3" => Some("audio/mpeg"),
            "wav" => Some("audio/wav"),
            "mp4" => Some("video/mp4"),
            "json" => Some("application/json"),
            _ => None,
        }
    });
    let is_fallbackable = |mime: &str| {
        !mime.is_empty()
            && mime != "application/octet-stream"
            && !mime.starts_with("image/")
            && mime != "application/pdf"
            && !mime.starts_with("text/")
            && !mime.starts_with("application/json")
    };
    if is_fallbackable(declared) {
        declared.to_owned()
    } else if let Some(mime) = ext_mime.filter(|mime| is_fallbackable(mime)) {
        mime.to_owned()
    } else if declared == "text/plain" || declared == "application/x-directory" || declared.starts_with("text/") {
        declared.to_owned()
    } else {
        "application/octet-stream".into()
    }
}

/// Attachment admission failure (TS `AttachmentError` → `field: "files"`).
fn attachment_invalid(message: String) -> Reply {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError { tag: InvalidRequestError::TAG.into(), kind: None, message, field: Some("files".into()) },
    )
}

const DEFAULT_MESSAGES_LIMIT: usize = 50;

#[derive(Serialize, Deserialize)]
struct MessageCursor {
    id: String,
    order: String,
    direction: String,
}

/// Encode a TS-compatible opaque cursor (`Buffer.from(JSON).toString("base64url")`).
fn encode_cursor(id: &str, order: &str, direction: &str) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let payload = MessageCursor { id: id.to_owned(), order: order.to_owned(), direction: direction.to_owned() };
    URL_SAFE_NO_PAD.encode(serde_json::to_string(&payload).unwrap_or_default())
}

fn decode_cursor(raw: &str) -> Option<MessageCursor> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    let cursor: MessageCursor = serde_json::from_slice(&bytes).ok()?;
    if !matches!(cursor.order.as_str(), "asc" | "desc") || !matches!(cursor.direction.as_str(), "previous" | "next") {
        return None;
    }
    Some(cursor)
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if js::decode_component(k).unwrap_or_else(|| k.to_owned()) == key {
            Some(js::decode_component(v).unwrap_or_else(|| v.to_owned()))
        } else {
            None
        }
    })
}

/// `DELETE /api/session/:sessionID/inbox/:inboxID`: cancel a pending item. Missing
/// sessions are 404; missing/delivered items are a no-op like TS (`InboxConflictError`
/// is swallowed by the cancel handler).
async fn inbox_cancel(id: String, inbox_id: &str, store: &Store, bus: &EventBus) -> Reply {
    let decoded = js::decode_component(inbox_id).unwrap_or_else(|| inbox_id.to_owned());
    match store.cancel_inbox(&id, &decoded).await? {
        Ok(()) => {
            event_bus::publish_inbox_cancelled(bus, &id, &decoded);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(Rejection::Missing) => not_found(id),
        Err(Rejection::Conflict) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
    }
}

#[derive(Deserialize)]
struct InboxUpdate {
    delivery: SessionInboxDelivery,
}

/// `PATCH /api/session/:sessionID/inbox/:inboxID` with `{delivery}`: change a pending
/// item's delivery. Missing sessions are 404; missing/delivered items are 409
/// (`Pending input cannot change to <delivery>: <inboxID>`); steering wakes execution.
async fn inbox_update(
    id: String,
    inbox_id: &str,
    body: Incoming,
    store: &Store,
    coordinator: &Coordinator,
    bus: &EventBus,
) -> Reply {
    let input: InboxUpdate = match decode(body).await {
        Ok(input) => input,
        Err((status, reason)) => return invalid(status, "Payload", reason),
    };
    if matches!(input.delivery, SessionInboxDelivery::Unknown(_)) {
        return invalid(StatusCode::BAD_REQUEST, "Payload", "Expected delivery to be steer or queue".into());
    }
    let decoded = js::decode_component(inbox_id).unwrap_or_else(|| inbox_id.to_owned());
    match store.set_inbox_delivery(&id, &decoded, input.delivery.clone()).await? {
        Ok(()) => {
            event_bus::publish_inbox_delivery_changed(bus, &id, &decoded, input.delivery.clone());
            if matches!(input.delivery, SessionInboxDelivery::Steer) {
                coordinator.wake(&id, Promotable::Steer).await;
            }
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(Rejection::Missing) => not_found(id),
        Err(Rejection::Conflict) => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                resource: Some(decoded.clone()),
                message: format!("Pending input cannot change to {}: {decoded}", delivery_name(&input.delivery)),
            },
        ),
    }
}

fn delivery_name(delivery: &SessionInboxDelivery) -> &'static str {
    match delivery {
        SessionInboxDelivery::Steer => "steer",
        SessionInboxDelivery::Queue => "queue",
        SessionInboxDelivery::Unknown(_) => "unknown",
    }
}

/// `GET /api/session/:sessionID/message/:messageID`: one visible message. Missing
/// sessions are `SessionNotFoundError`; missing messages are `MessageNotFoundError`
/// (session-checked first, like TS).
async fn message_get(id: String, message_id: &str, store: &Store) -> Reply {
    let decoded = js::decode_component(message_id).unwrap_or_else(|| message_id.to_owned());
    match store.message(&id, &decoded).await? {
        None => not_found(id),
        Some(Some(message)) => data(message),
        Some(None) => json(
            StatusCode::NOT_FOUND,
            MessageNotFoundError {
                tag: MessageNotFoundError::TAG.into(),
                session_id: id,
                message_id: decoded.clone(),
                message: format!("Message not found: {decoded}"),
            },
        ),
    }
}

/// `GET /api/session/:sessionID/message` with `limit/order/type/cursor`, porting
/// `server.message` + `SessionStore.messageRows`: default limit 50, default order
/// desc, cursor and order are mutually exclusive, invalid cursors are 400s.
async fn messages_page(id: String, query: Option<&str>, store: &Store) -> Reply {
    let cursor_raw = query_value(query, "cursor");
    let order_raw = query_value(query, "order");
    if cursor_raw.is_some() && order_raw.is_some() {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidCursorError {
                tag: InvalidCursorError::TAG.into(),
                message: "Cursor cannot be combined with order".into(),
            },
        );
    }
    let decoded = match &cursor_raw {
        Some(raw) => match decode_cursor(raw) {
            Some(cursor) => Some(cursor),
            None => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidCursorError { tag: InvalidCursorError::TAG.into(), message: "Invalid cursor".into() },
                );
            }
        },
        None => None,
    };
    let limit: usize = match query_value(query, "limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(value @ 1..=200) => value,
            _ => {
                return invalid(StatusCode::BAD_REQUEST, "Query", "limit must be an integer between 1 and 200".into());
            }
        },
        None => DEFAULT_MESSAGES_LIMIT,
    };
    let requested_order = decoded
        .as_ref()
        .map(|cursor| cursor.order.clone())
        .or_else(|| order_raw.clone())
        .unwrap_or_else(|| "desc".to_owned());
    if !matches!(requested_order.as_str(), "asc" | "desc") {
        return invalid(StatusCode::BAD_REQUEST, "Query", "order must be asc or desc".into());
    }
    let message_type = query_value(query, "type");
    let cursor_arg = decoded.as_ref().map(|cursor| (cursor.id.clone(), cursor.direction.as_str()));
    match store.messages_page(&id, limit, &requested_order, message_type.as_deref(), cursor_arg).await? {
        Some(data) => {
            let first = data.first();
            let last = data.last();
            json(
                StatusCode::OK,
                SessionMessagesResponse {
                    cursor: SessionMessagesResponseCursor {
                        // TS always emits both keys (`null` on an empty page).
                        previous: Some(first.map(|message| encode_cursor(message.id(), &requested_order, "previous"))),
                        next: Some(last.map(|message| encode_cursor(message.id(), &requested_order, "next"))),
                    },
                    data,
                },
            )
        }
        None => not_found(id),
    }
}

const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// Normalize prompt input attachments (`uri` = data: URL, file: URL inside the session
/// location, or media: ref) into canonical stored attachments, mirroring TS
/// `materializeAttachment` for the text cases: data URIs decode directly, file URIs read
/// from disk confined to the location. Media mimes other than text/directory are refused
/// here (media lowering/bounding is a later slice), as are `media:` refs and external files.
/// Resolve prompt skill attachments to their prepared text, mirroring TS
/// `SessionPrompt` selection for the builtin skills: unknown ids fail with
/// `SkillNotFound`. Disk-discovered skills resolve through the same builtin table
/// for now (the catalog probe covers discovery separately).
fn resolve_skill_attachments(
    requested: &[opencode_api_types::PromptInputSkillAttachment],
) -> Result<Vec<PromptSkillAttachment>, Reply> {
    let mut out = Vec::new();
    for attachment in requested {
        let id = attachment.id.as_str();
        let (name, content) = match id {
            "opencode" => ("OpenCode", include_str!("catalogs/assets/opencode.md")),
            "report" => ("Report", include_str!("catalogs/assets/report.md")),
            "browser" => ("Browser", include_str!("catalogs/assets/browser-skill.md")),
            "codemode-agents" => ("Code Mode agents", include_str!("catalogs/assets/codemode-agents.md")),
            _ => {
                return Err(invalid(StatusCode::NOT_FOUND, "Payload", format!("Skill not found: {id}")));
            }
        };
        let directory = format!("skill://{id}");
        let text = format!(
            "<skill_content name=\"{name}\">\n# Skill: {name}\n\n{}\n\nBase directory for this skill: {directory}\nRelative paths in this skill (e.g., scripts/, reference/) are relative to this base directory.\nNote: file list is sampled.\n\n<skill_files>\n</skill_files>\n</skill_content>",
            content.trim()
        );
        out.push(PromptSkillAttachment {
            id: attachment.id.clone(),
            name: name.into(),
            text: Some(text),
            mention: attachment.mention.clone(),
        });
    }
    Ok(out)
}

async fn materialize_attachments(
    inputs: &[PromptInputFileAttachment],
    root: &str,
    store: &Store,
) -> Result<Vec<PromptFileAttachment>, Reply> {
    let mut out = Vec::new();
    for input in inputs {
        let (bytes, mime, source) = if let Some(rest) = input.uri.strip_prefix("data:") {
            let Some(comma) = rest.find(',') else {
                return Err(invalid(StatusCode::BAD_REQUEST, "Payload", "Invalid data URL attachment".into()));
            };
            let header = &rest[..comma];
            let declared = header.split(';').next().unwrap_or("").trim().to_lowercase();
            let payload = &rest[comma + 1..];
            let decoded = if header.contains(";base64") {
                base64::engine::general_purpose::STANDARD
                    .decode(payload)
                    .map_err(|_| invalid(StatusCode::BAD_REQUEST, "Payload", "Invalid base64 attachment".into()))?
            } else {
                payload.bytes().collect::<Vec<u8>>()
            };
            let mime = if declared.is_empty() { "text/plain".to_owned() } else { declared };
            (decoded, mime, input.source.clone().unwrap_or(PromptFileSource::Inline(Default::default())))
        } else if input.uri.starts_with("file://") {
            let path_text = input.uri.strip_prefix("file://").unwrap_or(&input.uri);
            match read_location_file(root, path_text) {
                Ok((bytes, mime)) => {
                    (bytes, mime, input.source.clone().unwrap_or(PromptFileSource::Inline(Default::default())))
                }
                Err(()) => {
                    return Err(invalid(
                        StatusCode::BAD_REQUEST,
                        "Payload",
                        format!("Attachment not found: {}", input.uri),
                    ));
                }
            }
        } else if let Some(hash) = input.uri.strip_prefix("media:") {
            // `media:<sha256>` re-admission (TS `readBlobAttachment`): the blob
            // was normalized at first admission, so bytes go back unchanged.
            if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
                return Err(attachment_invalid(format!("Attachment is no longer stored: {}", input.uri)));
            }
            let row = store.blob_by_hash(hash).await.unwrap_or_default();
            let Some(row) = row else {
                return Err(attachment_invalid(format!("Attachment is no longer stored: {}", input.uri)));
            };
            let bytes = match tokio::fs::read(super::blob::blob_file_pub(hash)).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return Err(attachment_invalid(format!("Attachment is no longer stored: {}", input.uri)));
                }
            };
            (bytes, row.mime.clone(), input.source.clone().unwrap_or(PromptFileSource::Inline(Default::default())))
        } else {
            return Err(attachment_invalid(format!("Unsupported attachment URI: {}", input.uri)));
        };
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(invalid(
                StatusCode::BAD_REQUEST,
                "Payload",
                "Attachment exceeds the 20971520 byte limit".into(),
            ));
        }
        // TS never rejects unknown types at admission: detected MIME wins,
        // else the declared type (non-octet-stream, non-image/pdf/textual),
        // else octet-stream — the history lowering degrades unsupported media
        // to an `ERROR: Cannot read …` text part for this model.
        let mime = attachment_mime(&bytes, &mime, input.name.as_deref());
        out.push(PromptFileAttachment {
            data: PromptBase64::from(base64::engine::general_purpose::STANDARD.encode(&bytes)),
            mime,
            source,
            name: input.name.clone(),
            description: input.description.clone(),
            mention: input.mention.clone(),
        });
    }
    Ok(out)
}

/// Persist prompt attachment bytes as content-addressed blobs (`SessionBlob`
/// externalization): file + row per distinct hash, so `media.get` can serve
/// them later by hash. Best-effort: prompt admission must not fail on it.
async fn register_attachment_blobs(store: &Store, session_id: &str, files: &[PromptFileAttachment]) {
    use base64::Engine as _;
    use ring::digest::{SHA256, digest};
    for file in files {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(file.data.0.as_str()) else { continue };
        if bytes.is_empty() {
            continue;
        }
        let hash = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let _ = hash.len();
        let hash = {
            let raw = digest(&SHA256, &bytes);
            raw.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let path = super::blob::blob_file_pub(&hash);
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        let _ = tokio::fs::write(&path, &bytes).await;
        let mime = opencode_ai::detect_media_type(&bytes[..bytes.len().min(64)])
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| file.mime.clone());
        let id = format!("blob_{}", opencode_api::id::descending());
        let now = opencode_util::time::now_ms() as f64;
        let _ = store
            .blob_insert(&super::session_store::BlobRow {
                id,
                session_id: Some(session_id.to_owned()),
                hash,
                mime,
                bytes: bytes.len() as u64,
                name: file.name.clone(),
                width: None,
                height: None,
                duration_ms: None,
                metadata: None,
                time_created: now,
                time_updated: now,
            })
            .await;
    }
}

fn read_location_file(root: &str, path_text: &str) -> Result<(Vec<u8>, String), ()> {
    let canonical_root = std::fs::canonicalize(root).map_err(|_| ())?;
    let joined = if std::path::Path::new(path_text).is_absolute() {
        std::path::PathBuf::from(path_text)
    } else {
        canonical_root.join(path_text)
    };
    let canonical = std::fs::canonicalize(&joined).map_err(|_| ())?;
    if !canonical.starts_with(&canonical_root) {
        return Err(());
    }
    if canonical.is_dir() {
        return Ok((Vec::new(), "application/x-directory".to_owned()));
    }
    let bytes = std::fs::read(&canonical).map_err(|_| ())?;
    Ok((bytes, "text/plain".to_owned()))
}
