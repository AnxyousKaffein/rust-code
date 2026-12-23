//! In-process event bus for the native preview server.
//!
//! The TS server publishes session lifecycle events (step started/ended, text deltas,
//! tool called/success, ...) onto the HTTP event stream for every open
//! `GET /api/event` subscriber, filtered by the requested `types`. This module is the
//! Rust equivalent for the preview: a bounded broadcast fan-out. Publishing never
//! blocks the runner — a lagging subscriber drops events instead of back-pressuring
//! execution, matching the live-only nature of deltas.

use std::sync::Arc;

use tokio::sync::broadcast;

/// Bounded queue per subscriber. Live deltas are ephemeral; durable boundaries are
/// re-derived from message reads, so dropping under lag is acceptable (and bounded).
const CAPACITY: usize = 256;

/// One attached SSE stream (`SpaceStore.attach`): its directed sender reaches it
/// whatever its `types` filter, plus the spaces it subscribed to.
struct AttachedStream {
    sender: broadcast::Sender<String>,
    spaces: std::collections::HashSet<String>,
}

static STREAMS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, AttachedStream>>> =
    std::sync::OnceLock::new();

fn streams() -> &'static std::sync::Mutex<std::collections::HashMap<String, AttachedStream>> {
    STREAMS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[derive(Clone, Default)]
pub(super) struct EventBus {
    sender: Arc<std::sync::OnceLock<broadcast::Sender<String>>>,
}

impl EventBus {
    pub(super) fn new() -> Self {
        Self::default()
    }

    fn sender(&self) -> broadcast::Sender<String> {
        self.sender.get_or_init(|| broadcast::channel(CAPACITY).0).clone()
    }

    /// Publish one rendered `data:` payload (without framing). Never blocks.
    pub(super) fn publish(&self, payload: String) {
        let _ = self.sender().send(payload);
    }

    /// Subscribe to future events. The receiver ends when all senders are dropped or
    /// the body is dropped by the HTTP layer.
    pub(super) fn subscribe(&self) -> broadcast::Receiver<String> {
        self.sender().subscribe()
    }

    /// Register an open SSE stream id so space subscriptions can address it
    /// (`SpaceStore.attach`). The id comes from `server.connected`. Returns the
    /// directed receiver the SSE stream drains alongside the broadcast.
    pub(super) fn attach_stream(&self, stream_id: &str) -> broadcast::Receiver<String> {
        let (sender, receiver) = broadcast::channel(CAPACITY);
        streams()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(stream_id.to_owned(), AttachedStream { sender, spaces: std::collections::HashSet::new() });
        receiver
    }

    /// Forget an open SSE stream id when its HTTP stream ends.
    pub(super) fn detach_stream(&self, stream_id: &str) {
        streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(stream_id);
    }

    /// Whether `stream_id` names an open SSE stream.
    pub(super) fn has_stream(&self, stream_id: &str) -> bool {
        streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains_key(stream_id)
    }

    /// Subscribe one attached stream to spaces (`SpaceStore.subscribe`): later
    /// `space.write` changes for those spaces are delivered directed to it.
    pub(super) fn subscribe_spaces(&self, stream_id: &str, spaces: &[String]) {
        if let Some(attached) = streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(stream_id) {
            attached.spaces.extend(spaces.iter().cloned());
        }
    }

    /// Stop delivering spaces to one attached stream (`SpaceStore.unsubscribe`).
    pub(super) fn unsubscribe_spaces(&self, stream_id: &str, spaces: &[String]) {
        if let Some(attached) = streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get_mut(stream_id) {
            for space in spaces {
                attached.spaces.remove(space);
            }
        }
    }

    /// Deliver one rendered space change only to streams subscribed to its space
    /// (`SpaceStore` live delivery), never to the broadcast: unsubscribed streams
    /// and other spaces see nothing, whatever their `types` filter.
    pub(super) fn publish_space(&self, space: &str, payload: String) {
        let guard = streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for attached in guard.values() {
            if attached.spaces.contains(space) {
                let _ = attached.sender.send(payload.clone());
            }
        }
    }

    /// Deliver one rendered payload to a single attached stream (`SpaceStore`
    /// catch-up/resync for one subscription).
    pub(super) fn publish_to_stream(&self, stream_id: &str, payload: String) {
        let guard = streams().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(attached) = guard.get(stream_id) {
            let _ = attached.sender.send(payload);
        }
    }
}

// ---------------------------------------------------------------------------
// Session bookkeeping events (inbox / execution / usage), mirroring the TS
// `bus.publish` sites in `session/inbox.ts`, `session/execution.ts` and
// `session/projector.ts`. Payloads are rendered here so callers stay decoupled
// from the wire shapes.
// ---------------------------------------------------------------------------

use opencode_api_types::{
    SessionCreatedDurable, SessionDeletedDurable, SessionExecutionStarted, SessionID, SessionInboxDelivered,
    SessionInboxDeliveredData, SessionInboxEnqueued, SessionInboxEnqueuedData, SessionInboxItem, SessionInboxItemUser,
    SessionInstructionsUpdated, SessionInstructionsUpdatedData, SessionMessageID, SessionUsageUpdated,
    SessionUsageUpdatedData, TokenUsageInfo,
};

fn bookkeeping_id() -> opencode_api_types::EventID {
    format!("evt_{}", opencode_api::id::ascending()).into()
}

fn bookkeeping_created(session_id: &str) -> SessionCreatedDurable {
    SessionCreatedDurable { aggregate_id: session_id.to_owned(), seq: 0.into(), version: 2 }
}

/// `session.inbox.enqueued`: a prompt was admitted durably (idempotent retries publish
/// again in TS, which reconciles by id; the preview publishes on every successful admit).
pub(super) fn publish_inbox_enqueued(bus: &EventBus, session_id: &str, inbox_id: &str, item: SessionInboxItem) {
    let payload = SessionInboxEnqueued {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: SessionInboxEnqueuedData {
            session_id: SessionID::from(session_id),
            inbox_id: SessionMessageID::from(inbox_id),
            item,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.inbox.delivered`: an admitted item was promoted to a visible message.
pub(super) fn publish_inbox_delivered(bus: &EventBus, session_id: &str, inbox_id: &str) {
    let payload = SessionInboxDelivered {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: SessionInboxDeliveredData {
            session_id: SessionID::from(session_id),
            inbox_id: SessionMessageID::from(inbox_id),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.synthetic` (TS `SessionEvent.Synthetic`): the runner-injected
/// notice (REPL reset after compaction / `execute`).
pub(super) fn publish_synthetic(
    bus: &EventBus,
    session_id: &str,
    text: &str,
    description: Option<&str>,
    message: Option<&opencode_api_types::SessionMessageInfo>,
) {
    let metadata = message.and_then(|message| message.metadata().cloned());
    let payload = opencode_api_types::SessionSynthetic {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionSyntheticData {
            session_id: SessionID::from(session_id),
            text: text.to_owned(),
            description: description.map(ToOwned::to_owned),
            metadata,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.compaction.started` (manual delivery opens the compaction
/// message; the runner publishes it when consuming the control).
pub(super) fn publish_compaction_started(bus: &EventBus, session_id: &str, input_id: Option<&str>) {
    publish_compaction_started_reason(
        bus,
        session_id,
        input_id,
        opencode_api_types::SessionMessageCompactionRunningReason::Manual,
    );
}

pub(super) fn publish_compaction_started_reason(
    bus: &EventBus,
    session_id: &str,
    input_id: Option<&str>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
) {
    let payload = opencode_api_types::SessionCompactionStarted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionCompactionStartedData {
            session_id: SessionID::from(session_id),
            reason,
            input_id: input_id.map(SessionMessageID::from),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.compaction.ended` (summary persisted).
pub(super) fn publish_compaction_ended(
    bus: &EventBus,
    session_id: &str,
    summary: &str,
    model: Option<opencode_api_types::ModelRef>,
    tokens: Option<opencode_api_types::TokenUsageInfo>,
) {
    publish_compaction_ended_reason(
        bus,
        session_id,
        summary,
        model,
        tokens,
        opencode_api_types::SessionMessageCompactionRunningReason::Manual,
    );
}

pub(super) fn publish_compaction_ended_reason(
    bus: &EventBus,
    session_id: &str,
    summary: &str,
    model: Option<opencode_api_types::ModelRef>,
    tokens: Option<opencode_api_types::TokenUsageInfo>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
) {
    publish_compaction_ended_reason_keep(bus, session_id, summary, model, tokens, reason, None);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn publish_compaction_ended_reason_keep(
    bus: &EventBus,
    session_id: &str,
    summary: &str,
    model: Option<opencode_api_types::ModelRef>,
    tokens: Option<opencode_api_types::TokenUsageInfo>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    keep_id: Option<&str>,
) {
    publish_compaction_ended_reason_native(bus, session_id, summary, model, tokens, reason, keep_id, None);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn publish_compaction_ended_reason_native(
    bus: &EventBus,
    session_id: &str,
    summary: &str,
    model: Option<opencode_api_types::ModelRef>,
    tokens: Option<opencode_api_types::TokenUsageInfo>,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
    keep_id: Option<&str>,
    native: Option<opencode_api_types::SessionMessageNative>,
) {
    let metadata = keep_id.map(|keep_id| {
        indexmap::IndexMap::from([("keepID".to_owned(), serde_json::Value::String(keep_id.to_owned()))])
    });
    let payload = opencode_api_types::SessionCompactionEnded {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionCompactionEndedData {
            session_id: SessionID::from(session_id),
            reason,
            model,
            credential_id: None,
            native,
            text: summary.to_owned(),
            cost: None,
            tokens,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.compaction.failed`.
pub(super) fn publish_compaction_failed(
    bus: &EventBus,
    session_id: &str,
    input_id: Option<&str>,
    error: opencode_api_types::SessionStructuredError,
) {
    publish_compaction_failed_reason(
        bus,
        session_id,
        input_id,
        error,
        opencode_api_types::SessionMessageCompactionRunningReason::Manual,
    );
}

pub(super) fn publish_compaction_failed_reason(
    bus: &EventBus,
    session_id: &str,
    input_id: Option<&str>,
    error: opencode_api_types::SessionStructuredError,
    reason: opencode_api_types::SessionMessageCompactionRunningReason,
) {
    let payload = opencode_api_types::SessionCompactionFailed {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionCompactionFailedData {
            session_id: SessionID::from(session_id),
            reason,
            error,
            input_id: input_id.map(SessionMessageID::from),
            cost: None,
            tokens: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

pub(super) fn publish_compaction_enqueued(
    bus: &EventBus,
    session_id: &str,
    item: opencode_api_types::SessionInboxCompaction,
) {
    let inbox_id = item.id.0.clone();
    let delivery = item.delivery.clone();
    let payload_item = session_inbox_item_compaction(item);
    publish_inbox_enqueued(bus, session_id, &inbox_id, payload_item);
    let _ = delivery;
}

fn session_inbox_item_compaction(item: opencode_api_types::SessionInboxCompaction) -> SessionInboxItem {
    SessionInboxItem::Compaction(opencode_api_types::SessionInboxItemCompaction {
        r#type: Default::default(),
        payload: item.payload,
        delivery: item.delivery,
    })
}

/// `session.viewed`: the viewer observed an idle transition (durable).
pub(super) fn publish_viewed(bus: &EventBus, session_id: &str, idle: f64) {
    let payload = opencode_api_types::SessionViewed {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionViewedData { session_id: SessionID::from(session_id), idle },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `shell.created`: a shell command was spawned (`Shell.create`).
pub(super) fn publish_shell_created(bus: &EventBus, info: &opencode_api_types::ShellInfo) {
    let payload = opencode_api_types::ShellCreated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::ShellCreatedData { info: info.clone() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `shell.exited`: a shell command finished (exit/signal/timeout/killed).
pub(super) fn publish_shell_exited(bus: &EventBus, info: &opencode_api_types::ShellInfo) {
    let payload = opencode_api_types::ShellExited {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::ShellExitedData { id: info.id.clone(), exit: info.exit, status: info.status.clone() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `shell.deleted`: a shell command was removed.
pub(super) fn publish_shell_deleted(bus: &EventBus, id: &str) {
    let payload = opencode_api_types::ShellDeleted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::ShellDeletedData { id: id.into() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `filesystem.changed`: a watched file changed (ephemeral, location-scoped).
pub(super) fn publish_filesystem_changed(
    bus: &EventBus,
    location: &opencode_api_types::LocationRef,
    file: &str,
    event: opencode_api_types::FilesystemChangedDataEvent,
) {
    let payload = opencode_api_types::FilesystemChanged {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: Some(location.clone()),
        data: opencode_api_types::FilesystemChangedData { file: file.to_owned(), event },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `credential.updated`: a credential was added/renamed/removed (ephemeral, global).
pub(super) fn publish_credential_updated(bus: &EventBus, integration_id: &str, credential_id: &str) {
    let payload = opencode_api_types::CredentialUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::CredentialUpdatedData {
            integration_id: integration_id.into(),
            credential_id: credential_id.into(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `credential.switched`: an integration's active credential changed (ephemeral, global).
pub(super) fn publish_credential_switched(bus: &EventBus, integration_id: &str, credential_id: Option<&str>) {
    let payload = opencode_api_types::CredentialSwitched {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::CredentialSwitchedData {
            integration_id: integration_id.into(),
            credential_id: credential_id.map(Into::into),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `integration.updated`: the integration catalog or a connection status
/// changed (TS `Integration.Event.Updated`, empty data).
pub(super) fn publish_integration_updated(bus: &EventBus) {
    let payload = opencode_api_types::IntegrationUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: opencode_api_types::tag::IntegrationUpdated,
        location: None,
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `skill.updated`: the effective skill catalog changed.
pub(super) fn publish_skill_updated(bus: &EventBus, root: &str) {
    let location = Some(opencode_api_types::LocationRef { directory: root.into(), workspace_id: None });
    let payload = opencode_api_types::SkillUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: opencode_api_types::tag::SkillUpdated,
        location,
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `reference.updated`: the effective reference catalog changed.
pub(super) fn publish_reference_updated(bus: &EventBus, root: &str) {
    let location = Some(opencode_api_types::LocationRef { directory: root.into(), workspace_id: None });
    let payload = opencode_api_types::ReferenceUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: opencode_api_types::tag::ReferenceUpdated,
        location,
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `command.updated`: the effective command catalog changed.
pub(super) fn publish_command_updated(bus: &EventBus, root: &str) {
    let location = Some(opencode_api_types::LocationRef { directory: root.into(), workspace_id: None });
    let payload = opencode_api_types::CommandUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: opencode_api_types::tag::CommandUpdated,
        location,
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `worktree.updated`: a project's worktree inventory changed (ephemeral).
pub(super) fn publish_worktree_updated(bus: &EventBus, project_id: &str) {
    let payload = opencode_api_types::WorktreeUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::WorktreeUpdatedData { project_id: project_id.into() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `artifact.updated`: the artifact provider catalog changed (TS `State.changes`
/// over provider snapshots; the first notification announces a fresh location).
pub(super) fn publish_artifact_updated(bus: &EventBus, location: &opencode_api_types::LocationRef) {
    let payload = opencode_api_types::ArtifactUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: Some(location.clone()),
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `plugin.updated`: the plugin inventory changed (TS `State.changes` over
/// `[inventory, gui revisions]`; the first notification announces a fresh
/// location's activation, later ones only on inventory/gui-revision changes).
pub(super) fn publish_plugin_updated(bus: &EventBus, location: &opencode_api_types::LocationRef) {
    let payload = opencode_api_types::PluginUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: Some(location.clone()),
        data: opencode_api_types::de::NotNull(serde_json::json!({})),
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `project.updated`: a project's metadata changed (`Project.update`).
pub(super) fn publish_project_updated(bus: &EventBus, project: &opencode_api_types::Project) {
    let payload = opencode_api_types::ProjectUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::ProjectUpdatedData {
            id: project.id.clone(),
            canonical: project.canonical.clone(),
            vcs: project.vcs.clone(),
            name: project.name.clone(),
            icon: project.icon.clone(),
            commands: project.commands.clone(),
            time: project.time.clone(),
            sandboxes: project.sandboxes.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.revert.staged`: a revert boundary was staged (durable).
pub(super) fn publish_revert_staged(bus: &EventBus, session_id: &str, revert: &opencode_api_types::SessionRevert) {
    let payload = opencode_api_types::SessionRevertStaged {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionRevertStagedData {
            session_id: SessionID::from(session_id),
            revert: revert.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.revert.cleared`: the staged revert was cleared (durable).
pub(super) fn publish_revert_cleared(bus: &EventBus, session_id: &str) {
    let payload = opencode_api_types::SessionRevertCleared {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionArchivedData { session_id: SessionID::from(session_id) },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.revert.committed`: the staged revert was committed (durable).
pub(super) fn publish_revert_committed(bus: &EventBus, session_id: &str, to: &str) {
    let payload = opencode_api_types::SessionRevertCommitted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionRevertCommittedData { session_id: SessionID::from(session_id), to: to.into() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `form.created`: a form was created (ephemeral).
pub(super) fn publish_form_created(bus: &EventBus, form: &opencode_api_types::FormInfo) {
    let payload = opencode_api_types::FormCreated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::FormCreatedData { form: form.clone() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `form.replied`: a form was answered (ephemeral).
pub(super) fn publish_form_replied(
    bus: &EventBus,
    id: &str,
    session_id: &str,
    answer: &opencode_api_types::FormAnswer,
) {
    let payload = opencode_api_types::FormReplied {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::FormRepliedData {
            id: id.into(),
            session_id: session_id.to_owned(),
            answer: answer.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `form.cancelled`: a form was cancelled (ephemeral).
pub(super) fn publish_form_cancelled(bus: &EventBus, id: &str, session_id: &str) {
    let payload = opencode_api_types::FormCancelled {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::FormCancelledData { id: id.into(), session_id: session_id.to_owned() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `permission.asked`: a permission request is pending (ephemeral).
pub(super) fn publish_permission_asked(bus: &EventBus, request: &opencode_api_types::PermissionRequest) {
    let payload = opencode_api_types::PermissionAsked {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::PermissionAskedData {
            id: request.id.clone(),
            session_id: request.session_id.clone(),
            action: request.action.clone(),
            resources: request.resources.clone(),
            save: request.save.clone(),
            metadata: request.metadata.clone(),
            source: request.source.clone(),
            message: request.message.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `permission.replied`: a pending permission request settled (ephemeral).
pub(super) fn publish_permission_replied(bus: &EventBus, session_id: &str, request_id: &str, reply: &str) {
    let payload = opencode_api_types::PermissionReplied {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::PermissionRepliedData {
            session_id: opencode_api_types::SessionID::from(session_id.to_owned()),
            request_id: request_id.into(),
            reply: match reply {
                "always" => opencode_api_types::PermissionReply::Always,
                "reject" => opencode_api_types::PermissionReply::Reject,
                _ => opencode_api_types::PermissionReply::Once,
            },
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `pty.created`: a PTY session started (ephemeral).
pub(super) fn publish_pty_created(bus: &EventBus, info: &opencode_api_types::Pty) {
    let payload = opencode_api_types::PtyCreated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::PtyCreatedData { info: info.clone() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `pty.updated`: a PTY session changed (ephemeral).
pub(super) fn publish_pty_updated(bus: &EventBus, info: &opencode_api_types::Pty) {
    let payload = opencode_api_types::PtyUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::PtyCreatedData { info: info.clone() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `pty.deleted`: a PTY session was removed (ephemeral).
pub(super) fn publish_pty_deleted(bus: &EventBus, id: &str) {
    let payload = opencode_api_types::PtyDeleted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: opencode_api_types::PtyDeletedData { id: id.into() },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.execution.started`: the coordinator claimed a busy period.
pub(super) fn publish_execution_started(bus: &EventBus, session_id: &str) {
    let payload = SessionExecutionStarted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionArchivedData { session_id: SessionID::from(session_id) },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.usage.updated` (ephemeral): cumulative cost/tokens after a settle.
pub(super) fn publish_usage_updated(bus: &EventBus, session_id: &str, cost: f64, tokens: TokenUsageInfo) {
    let payload = SessionUsageUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        location: None,
        data: SessionUsageUpdatedData { session_id: SessionID::from(session_id), cost, tokens },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.inbox.cancelled`: a pending item was cancelled (`SessionInbox.cancel`).
pub(super) fn publish_inbox_cancelled(bus: &EventBus, session_id: &str, inbox_id: &str) {
    let payload = opencode_api_types::SessionInboxCancelled {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: SessionInboxDeliveredData {
            session_id: SessionID::from(session_id),
            inbox_id: SessionMessageID::from(inbox_id),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.inbox.delivery.changed`: a pending item's delivery changed (`steer`/`queue`).
pub(super) fn publish_inbox_delivery_changed(
    bus: &EventBus,
    session_id: &str,
    inbox_id: &str,
    delivery: opencode_api_types::SessionInboxDelivery,
) {
    let payload = opencode_api_types::SessionInboxDeliveryChanged {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionInboxDeliveryChangedData {
            session_id: SessionID::from(session_id),
            inbox_id: SessionMessageID::from(inbox_id),
            delivery,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.shell.started`: a user shell command began (`Session.shell`).
pub(super) fn publish_shell_started(bus: &EventBus, session_id: &str, shell: &opencode_api_types::ShellInfo) {
    let payload = opencode_api_types::SessionShellStarted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionShellStartedData {
            session_id: SessionID::from(session_id),
            shell: shell.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.shell.ended`: a user shell command finished with its output preview.
pub(super) fn publish_shell_ended(
    bus: &EventBus,
    session_id: &str,
    shell: &opencode_api_types::ShellInfo,
    output: &opencode_api_types::SessionMessageShellOutput,
) {
    let payload = opencode_api_types::SessionShellEnded {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionShellEndedData {
            session_id: SessionID::from(session_id),
            shell: shell.clone(),
            output: output.clone(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.skill.activated`: a skill was activated for a session (`Session.skill`).
pub(super) fn publish_skill_activated(bus: &EventBus, session_id: &str, skill_id: &str, name: &str, text: &str) {
    let payload = opencode_api_types::SessionSkillActivated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionSkillActivatedData {
            session_id: SessionID::from(session_id),
            id: skill_id.into(),
            name: name.into(),
            text: text.to_owned(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.agent.selected`: the session's agent changed (durable).
pub(super) fn publish_agent_selected(
    bus: &EventBus,
    session_id: &str,
    agent: opencode_api_types::AgentID,
    previous: Option<opencode_api_types::AgentID>,
) {
    let payload = opencode_api_types::SessionAgentSelected {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionAgentSelectedData { session_id: SessionID::from(session_id), agent, previous },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.model.selected`: the session's model changed (durable).
pub(super) fn publish_model_selected(
    bus: &EventBus,
    session_id: &str,
    model: opencode_api_types::ModelRef,
    previous: Option<opencode_api_types::ModelRef>,
) {
    let payload = opencode_api_types::SessionModelSelected {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionModelSelectedData { session_id: SessionID::from(session_id), model, previous },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.renamed`: the session's title changed (durable).
pub(super) fn publish_renamed(bus: &EventBus, session_id: &str, title: &str) {
    let payload = opencode_api_types::SessionRenamed {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionRenamedData {
            session_id: SessionID::from(session_id),
            title: title.to_owned(),
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.metadata.updated`: the session's metadata was replaced (durable).
pub(super) fn publish_metadata_updated(
    bus: &EventBus,
    session_id: &str,
    metadata: opencode_api_types::SessionMetadata,
) {
    let payload = opencode_api_types::SessionMetadataUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionMetadataUpdatedData { session_id: SessionID::from(session_id), metadata },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.permissions`: the session's permission ruleset was replaced (durable).
pub(super) fn publish_permissions_updated(
    bus: &EventBus,
    session_id: &str,
    permissions: opencode_api_types::PermissionRuleset,
) {
    let payload = opencode_api_types::SessionPermissions {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionPermissionsData { session_id: SessionID::from(session_id), permissions },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.archived` / `session.unarchived`: the session's archived state changed.
pub(super) fn publish_archived(bus: &EventBus, session_id: &str, archived: bool) {
    let id = bookkeeping_id();
    let created = opencode_util::time::now_ms() as f64;
    let durable = bookkeeping_created(session_id);
    let data = opencode_api_types::SessionArchivedData { session_id: SessionID::from(session_id) };
    let text = if archived {
        let payload = opencode_api_types::SessionArchived {
            id,
            created,
            metadata: None,
            r#type: Default::default(),
            durable,
            location: None,
            data,
        };
        serde_json::to_string(&payload)
    } else {
        let payload = opencode_api_types::SessionUnarchived {
            id,
            created,
            metadata: None,
            r#type: Default::default(),
            durable,
            location: None,
            data,
        };
        serde_json::to_string(&payload)
    };
    if let Ok(text) = text {
        bus.publish(text);
    }
}

/// `session.moved`: the session's location/project changed (durable).
pub(super) fn publish_moved(
    bus: &EventBus,
    session_id: &str,
    location: opencode_api_types::LocationRef,
    project_id: opencode_api_types::ProjectID,
    subpath: Option<opencode_api_types::RelativePath>,
) {
    let payload = opencode_api_types::SessionMoved {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: bookkeeping_created(session_id),
        location: None,
        data: opencode_api_types::SessionMovedData {
            session_id: SessionID::from(session_id),
            location,
            project_id,
            subpath,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// `session.inbox.cancelled` for one id (reused by move cancellation fan-out).
pub(super) fn publish_inbox_cancelled_one(bus: &EventBus, session_id: &str, inbox_id: &str) {
    publish_inbox_cancelled(bus, session_id, inbox_id);
}

/// `session.deleted`: the session (and its subtree) was removed (durable, v2).
pub(super) fn publish_deleted(bus: &EventBus, session_id: &str) {
    let payload = opencode_api_types::SessionDeleted {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: None,
        r#type: Default::default(),
        durable: opencode_api_types::SessionDeletedDurable {
            aggregate_id: session_id.to_owned(),
            seq: 0.into(),
            version: 2,
        },
        location: None,
        data: opencode_api_types::SessionArchivedData { session_id: SessionID::from(session_id) },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

/// Build the `SessionInboxItem` for a user prompt admission.
pub(super) fn user_inbox_item(
    payload: opencode_api_types::SessionInboxUserPayload,
    delivery: opencode_api_types::SessionInboxDelivery,
) -> SessionInboxItem {
    SessionInboxItem::User(SessionInboxItemUser { r#type: Default::default(), payload, delivery })
}

/// `session.instructions.updated` (initial baseline): published once per drain batch
/// before the first step, mirroring TS `InstructionState.commit` on first observation
/// (`delta` empty, no `text`, metadata `{instructions:{initial:true}}`).
pub(super) fn publish_instructions_initial(bus: &EventBus, session_id: &str) {
    let mut metadata = indexmap::IndexMap::new();
    metadata.insert("instructions".to_owned(), serde_json::json!({ "initial": true }));
    let payload = SessionInstructionsUpdated {
        id: bookkeeping_id(),
        created: opencode_util::time::now_ms() as f64,
        metadata: Some(metadata),
        r#type: Default::default(),
        durable: SessionDeletedDurable { aggregate_id: session_id.to_owned(), seq: 0.into(), version: 2 },
        location: None,
        data: SessionInstructionsUpdatedData {
            session_id: SessionID::from(session_id),
            delta: indexmap::IndexMap::new(),
            text: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&payload) {
        bus.publish(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn publish_reaches_subscriber() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        bus.publish("one".into());
        assert_eq!(rx.recv().await.unwrap(), "one");
    }

    #[tokio::test]
    async fn publish_without_subscribers_is_a_noop() {
        let bus = EventBus::new();
        bus.publish("dropped".into());
        let mut rx = bus.subscribe();
        bus.publish("kept".into());
        assert_eq!(rx.recv().await.unwrap(), "kept");
    }
}
