//! Session context usage attribution (`SessionContextUsage` subset):
//! active-epoch messages projected to wire items with TS classification and
//! estimators, calibrated against per-step provider prompt deltas.

use std::collections::HashMap;

use indexmap::IndexMap;
use opencode_api_types::{
    PromptFileAttachment, PromptFileSource, SessionContextUsageBucket, SessionContextUsageBucketID,
    SessionContextUsageBucketItem, SessionContextUsageCache, SessionContextUsageCacheTokens,
    SessionContextUsageItemRef, SessionContextUsageItemRefKind, SessionMessageInfo,
};

const IMAGE_TOKEN_ESTIMATE: i64 = 1500;
const PDF_TOKEN_ESTIMATE: i64 = 2000;

pub(super) fn estimate_tokens(chars: usize, cpt: f64) -> i64 {
    if chars == 0 { 0 } else { (chars as f64 / cpt).round() as i64 }
}

/// TS `promptCharsPerToken`: dense sources (codemode/tools/api) at 3.5, else 4.0.
pub(super) fn prompt_chars_per_token(source: &str) -> f64 {
    if source == "core/codemode" || source.starts_with("tool/") || source.starts_with("api/") { 3.5 } else { 4.0 }
}

pub(super) fn estimate_media(mime: &str, base64_length: i64) -> i64 {
    let mime = mime.to_lowercase();
    if mime.starts_with("image/") {
        IMAGE_TOKEN_ESTIMATE
    } else if mime == "application/pdf" {
        PDF_TOKEN_ESTIMATE
    } else if mime.starts_with("video/") {
        (base64_length as f64 / 500.0).ceil().max(IMAGE_TOKEN_ESTIMATE as f64) as i64
    } else if mime.starts_with("audio/") {
        (base64_length as f64 / 650.0).ceil() as i64
    } else {
        0
    }
}

fn snip(text: &str, max: usize) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect()
}

trait IfEmpty {
    fn if_empty(self, fallback: &str) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, fallback: &str) -> String {
        if self.is_empty() { fallback.to_owned() } else { self }
    }
}

fn msg_ref(message_id: &str, index: Option<i64>, name: Option<String>) -> SessionContextUsageItemRef {
    SessionContextUsageItemRef {
        kind: SessionContextUsageItemRefKind::Message,
        source: None,
        message_id: Some(message_id.to_owned().into()),
        part_id: None,
        index,
        name,
        tool_name: None,
    }
}

fn part_ref(
    message_id: &str,
    part_id: Option<String>,
    index: Option<i64>,
    name: Option<String>,
    tool_name: Option<String>,
) -> SessionContextUsageItemRef {
    SessionContextUsageItemRef {
        kind: SessionContextUsageItemRefKind::Part,
        source: None,
        message_id: Some(message_id.to_owned().into()),
        part_id,
        index,
        name,
        tool_name,
    }
}

#[derive(Clone)]
pub(super) struct WireItem {
    pub category: SessionContextUsageBucketID,
    pub title: String,
    pub chars: i64,
    pub tokens: i64,
    pub wire: String,
    pub role: opencode_api_types::SessionContextUsageRawRole,
    pub r#ref: SessionContextUsageItemRef,
    pub gid: Option<String>,
    pub dir_in: bool,
    pub is_cm: bool,
    pub meta: Option<String>,
    pub media_bytes: i64,
    pub media_dim: Option<(i64, i64, String)>,
}

#[derive(Clone)]
pub(super) struct StepEvent {
    pub seq: i64,
    pub message_id: String,
    pub prompt: i64,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub(super) enum EpochItem {
    Wire(WireItem),
    Step(StepEvent),
}

fn classify_tool(name: &str, input: &serde_json::Value) -> (SessionContextUsageBucketID, String, bool) {
    let get = |key: &str| input.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    match name {
        "read" | "edit" | "write" | "grep" | "glob" | "ls" | "list" => {
            let mut label = get("path");
            if label.is_empty() {
                label = get("filePath");
            }
            if label.is_empty() {
                label = get("pattern");
            }
            if label.is_empty() {
                label = name.to_owned();
            }
            (SessionContextUsageBucketID::Files, label, false)
        }
        "shell" | "bash" => {
            let label = snip(&get("command"), 48);
            (SessionContextUsageBucketID::Shell, label.if_empty("shell"), false)
        }
        "skill" => {
            let id = get("id");
            (SessionContextUsageBucketID::Skills, id.if_empty("skill"), false)
        }
        "subagent" | "task" => {
            let desc = snip(&get("description"), 48);
            (SessionContextUsageBucketID::Agents, desc.if_empty(name), false)
        }
        _ => (SessionContextUsageBucketID::Codemode, name.to_owned(), true),
    }
}

fn attachment_media(file: &PromptFileAttachment) -> (String, i64, i64) {
    // (mime, bytes, base64 length)
    match &file.source {
        PromptFileSource::Inline(_) => {
            let data = file.data.0.clone();
            let bytes = (data.len() as i64 * 3) / 4;
            (file.mime.clone(), bytes, data.len() as i64)
        }
        PromptFileSource::Uri(uri) => (file.mime.clone(), 0, uri.uri.len() as i64),
        PromptFileSource::Unknown(_) => (file.mime.clone(), 0, 0),
    }
}

/// Project active-epoch messages to wire/step items (`SessionContextUsage.projectMessages` subset).
pub(super) fn project_messages(messages: &[(i64, SessionMessageInfo)]) -> Vec<EpochItem> {
    use opencode_api_types::{
        SessionContextUsageRawRole, SessionMessageAssistantContentItem, SessionMessageAssistantToolState,
    };
    let mut items: Vec<EpochItem> = Vec::new();
    for (mi, (seq, message)) in messages.iter().enumerate() {
        let wire = format!("messages[{mi}]");
        match message {
            SessionMessageInfo::User(user) => {
                // Prepared skill attachments lead (TS wire prompt skills prefix).
                if let Some(skills) = &user.skills {
                    for skill in skills {
                        if let Some(text) = &skill.text
                            && !text.is_empty()
                        {
                            items.push(EpochItem::Wire(WireItem {
                                category: SessionContextUsageBucketID::Skills,
                                title: skill.name.0.clone(),
                                chars: text.chars().count() as i64,
                                tokens: estimate_tokens(text.chars().count(), 4.0),
                                wire: wire.clone(),
                                role: SessionContextUsageRawRole::User,
                                r#ref: msg_ref(&user.id.0, None, Some(skill.name.0.clone())),
                                gid: None,
                                dir_in: false,
                                is_cm: false,
                                meta: None,
                                media_bytes: 0,
                                media_dim: None,
                            }));
                        }
                    }
                }
                if !user.text.is_empty() {
                    items.push(EpochItem::Wire(WireItem {
                        category: SessionContextUsageBucketID::Chat,
                        title: snip(&user.text, 64).if_empty("User message"),
                        chars: user.text.chars().count() as i64,
                        tokens: estimate_tokens(user.text.chars().count(), 4.0),
                        wire: wire.clone(),
                        role: SessionContextUsageRawRole::User,
                        r#ref: msg_ref(&user.id.0, None, None),
                        gid: None,
                        dir_in: false,
                        is_cm: false,
                        meta: None,
                        media_bytes: 0,
                        media_dim: None,
                    }));
                }
                if let Some(files) = &user.files {
                    for (index, file) in files.iter().enumerate() {
                        let (mime, bytes, b64_len) = attachment_media(file);
                        let tokens = estimate_media(&mime, b64_len);
                        items.push(EpochItem::Wire(WireItem {
                            category: SessionContextUsageBucketID::Media,
                            title: file.name.clone().unwrap_or_else(|| mime.clone()),
                            chars: 0,
                            tokens,
                            wire: wire.clone(),
                            role: SessionContextUsageRawRole::User,
                            r#ref: msg_ref(&user.id.0, Some(index as i64), file.name.clone()),
                            gid: None,
                            dir_in: false,
                            is_cm: false,
                            meta: Some(mime),
                            media_bytes: bytes,
                            media_dim: None,
                        }));
                    }
                }
            }
            SessionMessageInfo::Synthetic(synthetic) => {
                items.push(EpochItem::Wire(WireItem {
                    category: SessionContextUsageBucketID::Notices,
                    title: synthetic.description.clone().unwrap_or_else(|| "notice".into()),
                    chars: synthetic.text.chars().count() as i64,
                    tokens: estimate_tokens(synthetic.text.chars().count(), 4.0),
                    wire: wire.clone(),
                    role: SessionContextUsageRawRole::User,
                    r#ref: msg_ref(&synthetic.id.0, None, None),
                    gid: None,
                    dir_in: false,
                    is_cm: false,
                    meta: None,
                    media_bytes: 0,
                    media_dim: None,
                }));
            }
            SessionMessageInfo::System(system) => {
                if !system.text.is_empty() {
                    items.push(EpochItem::Wire(WireItem {
                        category: SessionContextUsageBucketID::Notices,
                        title: system.description.clone().unwrap_or_else(|| "system update".into()),
                        chars: system.text.chars().count() as i64,
                        tokens: estimate_tokens(system.text.chars().count(), 4.0),
                        wire: wire.clone(),
                        role: SessionContextUsageRawRole::System,
                        r#ref: msg_ref(&system.id.0, None, None),
                        gid: None,
                        dir_in: false,
                        is_cm: false,
                        meta: None,
                        media_bytes: 0,
                        media_dim: None,
                    }));
                }
            }
            SessionMessageInfo::Skill(skill) => {
                items.push(EpochItem::Wire(WireItem {
                    category: SessionContextUsageBucketID::Skills,
                    title: skill.name.0.clone(),
                    chars: skill.text.chars().count() as i64,
                    tokens: estimate_tokens(skill.text.chars().count(), 4.0),
                    wire: wire.clone(),
                    role: SessionContextUsageRawRole::User,
                    r#ref: msg_ref(&skill.id.0, None, Some(skill.name.0.clone())),
                    gid: None,
                    dir_in: false,
                    is_cm: false,
                    meta: None,
                    media_bytes: 0,
                    media_dim: None,
                }));
            }
            SessionMessageInfo::Shell(shell) => {
                let text = shell.output.as_ref().map(|output| output.output.clone()).unwrap_or_default();
                items.push(EpochItem::Wire(WireItem {
                    category: SessionContextUsageBucketID::Shell,
                    title: snip(&shell.command, 48).if_empty("shell"),
                    chars: text.chars().count() as i64,
                    tokens: estimate_tokens(text.chars().count(), 3.5),
                    wire: wire.clone(),
                    role: SessionContextUsageRawRole::User,
                    r#ref: msg_ref(&shell.id.0, None, None),
                    gid: None,
                    dir_in: false,
                    is_cm: false,
                    meta: None,
                    media_bytes: 0,
                    media_dim: None,
                }));
            }
            SessionMessageInfo::Compaction(compaction) => {
                let text = match compaction {
                    opencode_api_types::SessionMessageCompaction::Completed(done) => done.summary.clone(),
                    _ => String::new(),
                };
                items.push(EpochItem::Wire(WireItem {
                    category: SessionContextUsageBucketID::Compaction,
                    title: "Compaction checkpoint".into(),
                    chars: text.chars().count() as i64,
                    tokens: estimate_tokens(text.chars().count(), 4.0),
                    wire: wire.clone(),
                    role: SessionContextUsageRawRole::User,
                    r#ref: SessionContextUsageItemRef {
                        kind: SessionContextUsageItemRefKind::Compaction,
                        source: None,
                        message_id: Some(message_id_of(message).into()),
                        part_id: None,
                        index: None,
                        name: None,
                        tool_name: None,
                    },
                    gid: None,
                    dir_in: false,
                    is_cm: false,
                    meta: None,
                    media_bytes: 0,
                    media_dim: None,
                }));
            }
            SessionMessageInfo::Assistant(assistant) => {
                let rsn_parts = assistant
                    .content
                    .iter()
                    .filter(|part| matches!(part, SessionMessageAssistantContentItem::Reasoning(_)))
                    .count();
                let rsn_tok = assistant.tokens.as_ref().map(|tokens| tokens.reasoning.max(0.0) as i64).unwrap_or(0);
                let mut rsn_seen = 0i64;
                for (pi, part) in assistant.content.iter().enumerate() {
                    let part_wire = format!("{wire}.content[{pi}]");
                    match part {
                        SessionMessageAssistantContentItem::Text(text) => {
                            items.push(EpochItem::Wire(WireItem {
                                category: SessionContextUsageBucketID::Chat,
                                title: snip(&text.text, 64).if_empty("Assistant reply"),
                                chars: text.text.chars().count() as i64,
                                tokens: estimate_tokens(text.text.chars().count(), 4.0),
                                wire: part_wire,
                                role: SessionContextUsageRawRole::Assistant,
                                r#ref: part_ref(&assistant.id.0, None, Some(pi as i64), None, None),
                                gid: None,
                                dir_in: false,
                                is_cm: false,
                                meta: None,
                                media_bytes: 0,
                                media_dim: None,
                            }));
                        }
                        SessionMessageAssistantContentItem::Reasoning(reasoning) => {
                            let tok = if rsn_tok > 0 && rsn_parts > 0 {
                                let base = rsn_tok / rsn_parts as i64;
                                let extra = if rsn_seen < rsn_tok % rsn_parts as i64 { 1 } else { 0 };
                                rsn_seen += 1;
                                base + extra
                            } else {
                                estimate_tokens(reasoning.text.chars().count(), 4.0)
                            };
                            items.push(EpochItem::Wire(WireItem {
                                category: SessionContextUsageBucketID::Reasoning,
                                title: if reasoning.text.is_empty() {
                                    "Encrypted thinking".into()
                                } else {
                                    snip(&reasoning.text, 64).if_empty("Reasoning")
                                },
                                chars: reasoning.text.chars().count() as i64,
                                tokens: tok,
                                wire: part_wire,
                                role: SessionContextUsageRawRole::Assistant,
                                r#ref: part_ref(&assistant.id.0, None, Some(pi as i64), Some("reasoning".into()), None),
                                gid: None,
                                dir_in: false,
                                is_cm: false,
                                meta: None,
                                media_bytes: 0,
                                media_dim: None,
                            }));
                        }
                        SessionMessageAssistantContentItem::Tool(tool) => {
                            let input = tool_input_json(tool);
                            let (cat, label, is_cm) = classify_tool(&tool.name, &input);
                            let chars = (tool.name.chars().count()
                                + serde_json::to_string(&input).unwrap_or_default().chars().count())
                                as i64;
                            items.push(EpochItem::Wire(WireItem {
                                category: cat.clone(),
                                title: label.clone(),
                                chars,
                                tokens: estimate_tokens(chars as usize, 3.5),
                                wire: part_wire.clone(),
                                role: SessionContextUsageRawRole::Assistant,
                                r#ref: part_ref(
                                    &assistant.id.0,
                                    Some(tool.id.clone()),
                                    None,
                                    None,
                                    Some(tool.name.clone()),
                                ),
                                gid: Some(format!("{}:{}", assistant.id.0, tool.id)),
                                dir_in: true,
                                is_cm,
                                meta: None,
                                media_bytes: 0,
                                media_dim: None,
                            }));
                            let result_text = tool_result_text(tool);
                            // Media results count separately (TS estimateMedia per file part).
                            if let SessionMessageAssistantToolState::Completed(state) = &tool.state {
                                for (ci, content) in state.content.iter().enumerate() {
                                    if let opencode_api_types::ToolContent::File(file) = content {
                                        let b64_len = file.uri.len() as i64;
                                        let tokens = estimate_media(&file.mime, b64_len);
                                        if tokens > 0 {
                                            items.push(EpochItem::Wire(WireItem {
                                                category: SessionContextUsageBucketID::Media,
                                                title: file.name.clone().flatten().unwrap_or_else(|| file.mime.clone()),
                                                chars: 0,
                                                tokens,
                                                wire: part_wire.clone(),
                                                role: SessionContextUsageRawRole::Assistant,
                                                r#ref: part_ref(
                                                    &assistant.id.0,
                                                    Some(tool.id.clone()),
                                                    Some(ci as i64),
                                                    file.name.clone().flatten(),
                                                    Some(tool.name.clone()),
                                                ),
                                                gid: None,
                                                dir_in: false,
                                                is_cm: false,
                                                meta: Some(file.mime.clone()),
                                                media_bytes: 0,
                                                media_dim: None,
                                            }));
                                        }
                                    }
                                }
                            }
                            if !result_text.is_empty() {
                                items.push(EpochItem::Wire(WireItem {
                                    category: cat,
                                    title: label,
                                    chars: result_text.chars().count() as i64,
                                    tokens: estimate_tokens(result_text.chars().count(), 3.5),
                                    wire: part_wire,
                                    role: SessionContextUsageRawRole::User,
                                    r#ref: part_ref(
                                        &assistant.id.0,
                                        Some(tool.id.clone()),
                                        None,
                                        None,
                                        Some(tool.name.clone()),
                                    ),
                                    gid: Some(format!("{}:{}", assistant.id.0, tool.id)),
                                    dir_in: false,
                                    is_cm,
                                    meta: None,
                                    media_bytes: 0,
                                    media_dim: None,
                                }));
                            }
                        }
                        SessionMessageAssistantContentItem::Unknown(_) => {}
                    }
                }
                if let Some(tokens) = &assistant.tokens {
                    items.push(EpochItem::Step(StepEvent {
                        seq: *seq,
                        message_id: assistant.id.0.clone(),
                        prompt: (tokens.input + tokens.cache.read + tokens.cache.write).max(0.0) as i64,
                        input: tokens.input.max(0.0) as i64,
                        output: tokens.output.max(0.0) as i64,
                        reasoning: tokens.reasoning.max(0.0) as i64,
                        cache_read: tokens.cache.read.max(0.0) as i64,
                        cache_write: tokens.cache.write.max(0.0) as i64,
                    }));
                }
            }
            _ => {}
        }
    }
    items
}

fn message_id_of(message: &SessionMessageInfo) -> String {
    use opencode_api_types::SessionMessageInfo as M;
    match message {
        M::User(m) => m.id.0.clone(),
        M::Synthetic(m) => m.id.0.clone(),
        M::System(m) => m.id.0.clone(),
        M::Skill(m) => m.id.0.clone(),
        M::Shell(m) => m.id.0.clone(),
        M::Assistant(m) => m.id.0.clone(),
        M::Compaction(m) => match m {
            opencode_api_types::SessionMessageCompaction::Completed(done) => done.id.0.clone(),
            opencode_api_types::SessionMessageCompaction::Running(running) => running.id.0.clone(),
            opencode_api_types::SessionMessageCompaction::Failed(failed) => failed.id.0.clone(),
            opencode_api_types::SessionMessageCompaction::Unknown(_) => String::new(),
        },
        _ => String::new(),
    }
}

fn tool_input_json(tool: &opencode_api_types::SessionMessageAssistantTool) -> serde_json::Value {
    use opencode_api_types::SessionMessageAssistantToolState;
    match &tool.state {
        SessionMessageAssistantToolState::Streaming(state) => {
            serde_json::to_value(&state.input).unwrap_or(serde_json::Value::Null)
        }
        SessionMessageAssistantToolState::Running(state) => {
            serde_json::to_value(&state.input).unwrap_or(serde_json::Value::Null)
        }
        SessionMessageAssistantToolState::Completed(state) => {
            serde_json::to_value(&state.input).unwrap_or(serde_json::Value::Null)
        }
        SessionMessageAssistantToolState::Error(state) => {
            serde_json::to_value(&state.input).unwrap_or(serde_json::Value::Null)
        }
        SessionMessageAssistantToolState::Unknown(raw) => raw.get("input").cloned().unwrap_or(serde_json::Value::Null),
    }
}

fn tool_result_text(tool: &opencode_api_types::SessionMessageAssistantTool) -> String {
    use opencode_api_types::{SessionMessageAssistantToolState, ToolContent};
    match &tool.state {
        SessionMessageAssistantToolState::Completed(state) => state
            .content
            .iter()
            .filter_map(|content| match content {
                ToolContent::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        SessionMessageAssistantToolState::Error(state) => state.error.message.clone(),
        _ => String::new(),
    }
}

pub(super) struct Attribution {
    pub buckets: Vec<SessionContextUsageBucket>,
    pub steps: Vec<opencode_api_types::SessionContextUsageStep>,
    pub estimated_total: i64,
    pub cache: opencode_api_types::SessionContextUsageCache,
    pub media: opencode_api_types::SessionContextUsageMedia,
    pub last_step: Option<StepEvent>,
}

struct MutItem {
    id: String,
    label: String,
    tokens: i64,
    chars: i64,
    r#ref: Option<SessionContextUsageItemRef>,
    in_tok: i64,
    out_tok: i64,
}

struct MutBucket {
    tokens: i64,
    count: i64,
    in_tok: i64,
    out_tok: i64,
    items: Vec<MutItem>,
}

/// `SessionContextUsage.attributeEpoch` subset (single-pass delta calibration).
pub(super) fn attribute_epoch(
    items: &[EpochItem],
    system: &[opencode_api_types::SessionContextUsagePromptPart],
    tools: &[opencode_api_types::SessionContextUsagePromptPart],
    top_items: usize,
) -> Attribution {
    let mut buckets: IndexMap<String, MutBucket> = IndexMap::new();
    fn get_bucket<'a>(buckets: &'a mut IndexMap<String, MutBucket>, id: &str) -> &'a mut MutBucket {
        buckets.entry(id.to_owned()).or_insert(MutBucket {
            tokens: 0,
            count: 0,
            in_tok: 0,
            out_tok: 0,
            items: Vec::new(),
        })
    }
    // Seed system-slice buckets first (baseline etc.), like TS.
    let mut system_seed: Vec<(String, i64, i64, String, SessionContextUsageItemRefKind)> = Vec::new();
    for (index, part) in system.iter().enumerate() {
        if part.tokens <= 0 {
            continue;
        }
        let category = "baseline";
        system_seed.push((
            category.into(),
            part.tokens,
            part.chars,
            format!("sys:{index}:{}", part.source),
            SessionContextUsageItemRefKind::System,
        ));
    }
    for (category, tokens, chars, id, _kind) in &system_seed {
        let bucket = get_bucket(&mut buckets, category);
        bucket.tokens += *tokens;
        bucket.count += 1;
        bucket.items.push(MutItem {
            id: id.clone(),
            label: "Base harness prompt".into(),
            tokens: *tokens,
            chars: *chars,
            r#ref: None,
            in_tok: 0,
            out_tok: 0,
        });
    }
    if !tools.is_empty() {
        let chars: i64 = tools.iter().map(|tool| tool.chars).sum();
        let tokens = estimate_tokens(chars as usize, 3.5);
        if tokens > 0 {
            let bucket = get_bucket(&mut buckets, "cm_catalog");
            bucket.tokens += tokens;
            bucket.count += 1;
            bucket.items.push(MutItem {
                id: "tools".into(),
                label: format!("Tool definitions ({})", tools.len()),
                tokens,
                chars,
                r#ref: None,
                in_tok: 0,
                out_tok: 0,
            });
        }
    }

    let last_idx = items.iter().rposition(|item| matches!(item, EpochItem::Step(_)));
    let merged: HashMap<String, ()> = HashMap::new();
    let _ = merged;
    let mut merged_items: HashMap<String, usize> = HashMap::new();
    let mut steps: Vec<opencode_api_types::SessionContextUsageStep> = Vec::new();
    let mut pending: HashMap<String, i64> = HashMap::new();
    let mut pending_evs: Vec<WireItem> = Vec::new();
    let mut media_count = 0i64;
    let mut media_bytes = 0i64;
    let mut dims: Vec<opencode_api_types::SessionContextUsageMediaDim> = Vec::new();
    let mut top_tok = -1i64;
    let mut top_label = String::new();
    let mut prev_prompt: Option<i64> = None;
    let mut last_step: Option<StepEvent> = None;
    let mut tot_in = 0i64;
    let mut tot_cr = 0i64;
    let mut tot_cw = 0i64;
    let mut misses = 0i64;
    let mut counter = 0usize;

    let slice_end = last_idx.map(|index| index + 1).unwrap_or(items.len());
    for item in &items[..slice_end] {
        match item {
            EpochItem::Wire(wire) => {
                if wire.meta.is_some() || wire.tokens > 0 && wire.chars == 0 {
                    media_count += 1;
                    media_bytes += wire.media_bytes;
                    if let Some((width, height, mime)) = &wire.media_dim {
                        dims.push(opencode_api_types::SessionContextUsageMediaDim {
                            width: *width,
                            height: *height,
                            mime: mime.clone(),
                        });
                    }
                }
                if wire.tokens > 0 {
                    pending_evs.push(wire.clone());
                }
            }
            EpochItem::Step(step) => {
                let is_first = prev_prompt.is_none();
                let delta = if is_first { step.prompt } else { step.prompt - prev_prompt.unwrap() };
                if !is_first
                    && delta < 0
                    && let Some(bucket) = buckets.get_mut("reasoning")
                    && bucket.tokens > 0
                {
                    let keep = (bucket.tokens + delta).max(0);
                    let scale = keep as f64 / bucket.tokens as f64;
                    bucket.tokens = keep;
                    for entry in &mut bucket.items {
                        entry.tokens = (entry.tokens as f64 * scale).round() as i64;
                    }
                    bucket.items.retain(|entry| entry.tokens > 0);
                    bucket.count = bucket.items.len() as i64;
                }
                let est_sum: i64 = pending_evs.iter().map(|wire| wire.tokens).sum();
                let ratio = if !is_first && delta > 0 && est_sum > 0 { delta as f64 / est_sum as f64 } else { 1.0 };
                let use_delta = !is_first && delta > 0 && est_sum > 0 && (0.3..=3.0).contains(&ratio);
                let mut remaining = delta;
                let count = pending_evs.len();
                for (index, wire) in pending_evs.iter().enumerate() {
                    let tok = if use_delta {
                        if index + 1 == count { remaining.max(0) } else { (wire.tokens as f64 * ratio).round() as i64 }
                    } else {
                        wire.tokens
                    };
                    remaining -= tok;
                    if tok <= 0 {
                        continue;
                    }
                    let category = bucket_name(&wire.category);
                    {
                        let bucket = get_bucket(&mut buckets, &category);
                        bucket.tokens += tok;
                        if wire.is_cm && wire.dir_in {
                            bucket.in_tok += tok;
                        }
                        if wire.is_cm && !wire.dir_in {
                            bucket.out_tok += tok;
                        }
                        if let Some(gid) = &wire.gid
                            && let Some(&pos) = merged_items.get(gid)
                        {
                            let entry = &mut bucket.items[pos];
                            entry.tokens += tok;
                            entry.chars += wire.chars;
                            if wire.dir_in {
                                entry.in_tok += tok;
                            }
                            if !wire.dir_in {
                                entry.out_tok += tok;
                            }
                        } else {
                            counter += 1;
                            let id = wire.gid.clone().unwrap_or_else(|| format!("item:{counter}"));
                            if let Some(gid) = &wire.gid {
                                merged_items.insert(gid.clone(), bucket.items.len());
                            }
                            bucket.count += 1;
                            bucket.items.push(MutItem {
                                id,
                                label: wire.title.clone(),
                                tokens: tok,
                                chars: wire.chars,
                                r#ref: Some(wire.r#ref.clone()),
                                in_tok: if wire.dir_in { tok } else { 0 },
                                out_tok: if !wire.dir_in { tok } else { 0 },
                            });
                        }
                    }
                    let entry = pending.entry(category).or_insert(0);
                    *entry += tok;
                    if tok > top_tok {
                        top_tok = tok;
                        top_label = wire.title.clone();
                    }
                }
                let mut primary: Option<String> = None;
                let mut best = -1i64;
                for (category, tok) in &pending {
                    if *tok > best {
                        best = *tok;
                        primary = Some(category.clone());
                    }
                }
                if primary.is_none() && is_first && !system.is_empty() {
                    primary = Some("baseline".into());
                }
                let label = {
                    let text = if !top_label.is_empty() {
                        top_label.clone()
                    } else if is_first {
                        "initial request".into()
                    } else {
                        "continuation".into()
                    };
                    text.chars().take(64).collect::<String>()
                };
                steps.push(opencode_api_types::SessionContextUsageStep {
                    seq: step.seq,
                    message_id: step.message_id.clone().into(),
                    prompt: step.prompt,
                    input: step.input,
                    output: step.output,
                    reasoning: step.reasoning,
                    cache_read: step.cache_read,
                    cache_write: step.cache_write,
                    delta,
                    primary: primary.as_deref().map(bucket_id_of),
                    label,
                });
                tot_in += step.input;
                tot_cr += step.cache_read;
                tot_cw += step.cache_write;
                if steps.len() > 1 && step.prompt > 0 && (step.cache_read as f64 / step.prompt as f64) < 0.5 {
                    misses += 1;
                }
                prev_prompt = Some(step.prompt);
                last_step = Some(step.clone());
                pending.clear();
                pending_evs.clear();
                top_tok = -1;
                top_label.clear();
            }
        }
    }
    if last_idx.is_none() {
        // No measured step: commit estimated items as-is.
        let pending_all = pending_evs.clone();
        for wire in &pending_all {
            let tok = wire.tokens;
            if tok <= 0 {
                continue;
            }
            let category = bucket_name(&wire.category);
            let bucket = get_bucket(&mut buckets, &category);
            bucket.tokens += tok;
            counter += 1;
            let id = wire.gid.clone().unwrap_or_else(|| format!("item:{counter}"));
            bucket.count += 1;
            bucket.items.push(MutItem {
                id,
                label: wire.title.clone(),
                tokens: tok,
                chars: wire.chars,
                r#ref: Some(wire.r#ref.clone()),
                in_tok: if wire.dir_in { tok } else { 0 },
                out_tok: if !wire.dir_in { tok } else { 0 },
            });
        }
    }

    let mut built: Vec<SessionContextUsageBucket> = buckets
        .into_iter()
        .filter(|(_, bucket)| bucket.tokens > 0)
        .map(|(id, mut bucket)| {
            bucket.items.sort_by_key(|item| std::cmp::Reverse(item.tokens));
            let is_codemode = id == "codemode";
            SessionContextUsageBucket {
                id: bucket_id_of(&id),
                tokens: bucket.tokens,
                count: bucket.count,
                items: bucket
                    .items
                    .into_iter()
                    .take(top_items)
                    .map(|entry| SessionContextUsageBucketItem {
                        id: entry.id,
                        label: entry.label,
                        tokens: entry.tokens,
                        chars: entry.chars,
                        r#ref: entry.r#ref,
                        in_tok: (is_codemode && entry.in_tok > 0).then_some(entry.in_tok),
                        out_tok: (is_codemode && entry.out_tok > 0).then_some(entry.out_tok),
                    })
                    .collect(),
                in_tok: (is_codemode && bucket.in_tok > 0).then_some(bucket.in_tok),
                out_tok: (is_codemode && bucket.out_tok > 0).then_some(bucket.out_tok),
            }
        })
        .collect();
    built.sort_by_key(|bucket| std::cmp::Reverse(bucket.tokens));
    let estimated_total: i64 = built.iter().map(|bucket| bucket.tokens).sum();
    let last = match &last_step {
        Some(step) => opencode_api_types::SessionContextUsageCacheTokens {
            input: step.input,
            cache_read: step.cache_read,
            cache_write: step.cache_write,
        },
        None => opencode_api_types::SessionContextUsageCacheTokens::default(),
    };
    Attribution {
        buckets: built,
        steps: steps.into_iter().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect(),
        estimated_total,
        cache: SessionContextUsageCache {
            last,
            session: SessionContextUsageCacheTokens { input: tot_in, cache_read: tot_cr, cache_write: tot_cw },
            misses,
        },
        media: opencode_api_types::SessionContextUsageMedia {
            count: media_count,
            bytes: media_bytes,
            dims: (!dims.is_empty()).then_some(dims),
        },
        last_step,
    }
}

fn bucket_name(id: &SessionContextUsageBucketID) -> String {
    use SessionContextUsageBucketID as B;
    match id {
        B::Codemode => "codemode",
        B::Files => "files",
        B::Shell => "shell",
        B::Agents => "agents",
        B::Media => "media",
        B::Compaction => "compaction",
        B::Notices => "notices",
        B::Skills => "skills",
        B::AgentsGlobal => "agents_global",
        B::AgentsLocal => "agents_local",
        B::Mcp => "mcp",
        B::CmCatalog => "cm_catalog",
        B::Baseline => "baseline",
        B::Reasoning => "reasoning",
        B::Chat => "chat",
        B::Unknown(_) => "chat",
    }
    .to_owned()
}

fn bucket_id_of(name: &str) -> SessionContextUsageBucketID {
    use SessionContextUsageBucketID as B;
    match name {
        "codemode" => B::Codemode,
        "files" => B::Files,
        "shell" => B::Shell,
        "agents" => B::Agents,
        "media" => B::Media,
        "compaction" => B::Compaction,
        "notices" => B::Notices,
        "skills" => B::Skills,
        "agents_global" => B::AgentsGlobal,
        "agents_local" => B::AgentsLocal,
        "mcp" => B::Mcp,
        "cm_catalog" => B::CmCatalog,
        "baseline" => B::Baseline,
        "reasoning" => B::Reasoning,
        "chat" => B::Chat,
        _ => B::Unknown(name.to_owned()),
    }
}

pub(super) fn build_raw_parts(
    system: &[opencode_api_types::SessionContextUsagePromptPart],
    tools: &[opencode_api_types::SessionContextUsagePromptPart],
    items: &[EpochItem],
    include_prompt: bool,
) -> Vec<opencode_api_types::SessionContextUsageRawPart> {
    use opencode_api_types::{SessionContextUsageRawRole, SessionContextUsageRawSlot};
    let mut parts: Vec<opencode_api_types::SessionContextUsageRawPart> = Vec::new();
    let mut offset: i64 = 0;
    let push = |part: opencode_api_types::SessionContextUsageRawPart,
                parts: &mut Vec<opencode_api_types::SessionContextUsageRawPart>,
                offset: &mut i64| {
        let tokens = part.tokens.max(0);
        let mut part = part;
        part.offset_tokens = *offset;
        *offset += tokens;
        parts.push(part);
    };
    for (index, slice) in system.iter().enumerate() {
        push(
            opencode_api_types::SessionContextUsageRawPart {
                index: parts.len() as i64,
                slot: SessionContextUsageRawSlot::System,
                wire: format!("system[{index}]"),
                role: SessionContextUsageRawRole::System,
                category: SessionContextUsageBucketID::Baseline,
                title: slice.label.clone(),
                chars: slice.chars.max(0),
                tokens: slice.tokens.max(0),
                offset_tokens: 0,
                meta: None,
                r#ref: Some(SessionContextUsageItemRef {
                    kind: SessionContextUsageItemRefKind::System,
                    source: Some(slice.source.clone()),
                    message_id: None,
                    part_id: None,
                    index: None,
                    name: None,
                    tool_name: None,
                }),
                text: if include_prompt { slice.text.clone() } else { None },
            },
            &mut parts,
            &mut offset,
        );
    }
    if !tools.is_empty() {
        let n = tools.len();
        let text = if include_prompt {
            Some(format!("[{}]", tools.iter().filter_map(|tool| tool.text.clone()).collect::<Vec<_>>().join(",")))
        } else {
            None
        };
        let chars = text
            .as_ref()
            .map(|value| value.chars().count() as i64)
            .unwrap_or_else(|| tools.iter().map(|tool| tool.chars).sum());
        push(
            opencode_api_types::SessionContextUsageRawPart {
                index: parts.len() as i64,
                slot: SessionContextUsageRawSlot::Tools,
                wire: "tools.definitions[]".into(),
                role: SessionContextUsageRawRole::Tools,
                category: SessionContextUsageBucketID::CmCatalog,
                title: format!("Tool definitions ({n})"),
                chars: chars.max(0),
                tokens: estimate_tokens(chars.max(0) as usize, 3.5),
                offset_tokens: 0,
                meta: Some(format!("{n} {}", if n == 1 { "tool" } else { "tools" })),
                r#ref: Some(SessionContextUsageItemRef {
                    kind: SessionContextUsageItemRefKind::Tools,
                    source: None,
                    message_id: None,
                    part_id: None,
                    index: None,
                    name: None,
                    tool_name: None,
                }),
                text,
            },
            &mut parts,
            &mut offset,
        );
    }
    for item in items {
        if let EpochItem::Wire(wire) = item {
            push(
                opencode_api_types::SessionContextUsageRawPart {
                    index: parts.len() as i64,
                    slot: SessionContextUsageRawSlot::Messages,
                    wire: wire.wire.clone(),
                    role: wire.role.clone(),
                    category: wire.category.clone(),
                    title: wire.title.clone(),
                    chars: wire.chars.max(0),
                    tokens: wire.tokens.max(0),
                    offset_tokens: 0,
                    meta: wire.meta.clone(),
                    r#ref: Some(wire.r#ref.clone()),
                    text: None,
                },
                &mut parts,
                &mut offset,
            );
        }
    }
    parts
}
