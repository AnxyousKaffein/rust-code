//! The preview owns a separate SQLite database. It does not migrate a user database.

use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;

use opencode_api_types::{
    ModelRef, Project, SessionInboxCompaction, SessionInboxDelivery, SessionInboxSynthetic, SessionInboxUser,
    SessionInfo, SessionInfoOutcome, SessionMessageCompaction, SessionMessageCompactionCompleted,
    SessionMessageCompactionFailed, SessionMessageCompactionRunning, SessionMessageCompactionRunningReason,
    SessionMessageInfo, SessionMessageSynthetic, SessionMessageUser, SessionStructuredError,
};
use opencode_util::{bail, error, time::now_ms};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;

const APPLICATION_ID: i32 = 0x4f435253; // OCRS
const SCHEMA_VERSION: i32 = 2;

/// `InstructionEntry.MaxValueBytes`.
pub(super) const MAX_INSTRUCTION_VALUE_BYTES: usize = 256 * 1024;

#[derive(Clone)]
pub(super) struct Store(Arc<Mutex<Connection>>);

/// `SessionCwdStore`: the experimental cwd placement lives inside the stored
/// `metadata` under this key (stripped from the public view, preserved across
/// `MetadataUpdated`).
const EXPERIMENTAL_CWD_KEY: &str = "$opencode_experimental_cwd";

pub(super) enum Rejection {
    Missing,
    Conflict,
}

/// Outcome of a saved-permission update (`PermissionSaved.ConflictError` subset).
pub(super) enum PermissionSavedOutcome {
    Missing,
    #[allow(dead_code)]
    Conflict {
        id: String,
        action: String,
        resource: String,
    },
}

/// One stored blob row (`BlobV2Table` subset).
#[derive(Clone)]
pub(super) struct BlobRow {
    pub id: String,
    pub session_id: Option<String>,
    pub hash: String,
    pub mime: String,
    pub bytes: u64,
    pub name: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    pub metadata: Option<String>,
    pub time_created: f64,
    pub time_updated: f64,
}

/// One stored artifact row (`ArtifactTable` subset).
#[derive(Clone)]
pub(super) struct ArtifactRow {
    pub id: String,
    pub project_id: String,
    pub session_id: Option<String>,
    pub directory: String,
    pub provider: String,
    pub title: String,
    pub entry: String,
    pub url: String,
    pub visibility: Option<String>,
    pub destination: Option<String>,
    pub manifest_json: String,
    pub receipt_json: Option<String>,
    pub time_created: i64,
    pub time_updated: i64,
}

/// One stored machine row (`MachineTable` subset).
#[derive(Clone)]
pub(super) struct MachineRow {
    pub id: String,
    pub key: Option<String>,
    pub invite_hash: Option<String>,
    pub invite_expires: Option<i64>,
    pub invite_replace: bool,
}

fn read_machine_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MachineRow> {
    Ok(MachineRow {
        id: row.get(0)?,
        key: row.get(1)?,
        invite_hash: row.get(2)?,
        invite_expires: row.get(3)?,
        invite_replace: row.get::<_, i64>(4)? != 0,
    })
}

fn read_artifact_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtifactRow> {
    Ok(ArtifactRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        session_id: row.get(2)?,
        directory: row.get(3)?,
        provider: row.get(4)?,
        title: row.get(5)?,
        entry: row.get(6)?,
        url: row.get(7)?,
        visibility: row.get(8)?,
        destination: row.get(9)?,
        manifest_json: row.get(10)?,
        receipt_json: row.get(11)?,
        time_created: row.get(12)?,
        time_updated: row.get(13)?,
    })
}

fn read_blob_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlobRow> {
    Ok(BlobRow {
        id: row.get(0)?,
        session_id: row.get(1)?,
        hash: row.get(2)?,
        mime: row.get(3)?,
        bytes: row.get::<_, i64>(4)? as u64,
        name: row.get(5)?,
        width: row.get(6)?,
        height: row.get(7)?,
        duration_ms: row.get(8)?,
        metadata: row.get(9)?,
        time_created: row.get::<_, i64>(10)? as f64,
        time_updated: row.get::<_, i64>(11)? as f64,
    })
}

fn read_credential_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<opencode_api_types::CredentialEntry> {
    let value_text: String = row.get(3)?;
    let value: opencode_api_types::CredentialValue = serde_json::from_str(&value_text)
        .unwrap_or(opencode_api_types::CredentialValue::Unknown(serde_json::Value::Null));
    Ok(opencode_api_types::CredentialEntry {
        id: row.get::<_, String>(0)?.into(),
        integration_id: row.get::<_, String>(1)?.into(),
        label: row.get(2)?,
        active: row.get::<_, Option<i64>>(4)?.unwrap_or(0) != 0,
        value,
    })
}

fn blob_row(db: &Connection, id: &str) -> error::Result<Option<BlobRow>> {
    let row: Option<BlobRow> = db
        .query_row(
            "SELECT id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated FROM blob_v2 WHERE id = ?1",
            [id],
            read_blob_row,
        )
        .optional()?;
    Ok(row)
}

/// Outcome of `SessionTransfer.import`.
pub(super) enum ImportOutcome {
    Created(Box<SessionInfo>),
    SessionConflict,
    MessageConflict,
    MissingParent(String),
}

/// Outcome of `revert_stage`.
pub(super) enum RevertStage {
    Staged(opencode_api_types::SessionRevert),
    MissingMessage,
}

/// One message row for session stats (`SessionStats.get` subset).
pub(super) struct StatsRow {
    pub session_id: String,
    pub parent_id: Option<String>,
    pub is_user: bool,
    pub time_created: f64,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub variant: Option<String>,
    pub input: f64,
    pub output: f64,
    pub reasoning: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub cost: f64,
}

/// One tool call row for session stats (from assistant `content` items).
pub(super) struct StatsToolRow {
    pub name: Option<String>,
    pub status: Option<String>,
    pub duration: Option<f64>,
}

/// Inputs for context usage (`SessionContextUsage.loadAndPrepare` subset).
pub(super) struct ContextUsageData {
    pub session_model: Option<opencode_api_types::ModelRef>,
    pub last_model: Option<opencode_api_types::ModelRef>,
    pub through_seq: i64,
    pub compaction_count: i64,
    pub last_usage: Option<(i64, i64, i64, i64, i64)>,
    /// Active-epoch messages with seqs (`SessionContextUsage.loadAndPrepare` subset).
    pub messages: Vec<(i64, opencode_api_types::SessionMessageInfo)>,
}

/// Outcome of turn-range resolution (`SessionDiff.turn` without snapshots).
pub(super) enum DiffRange {
    /// No user anchor: the diff is empty.
    Empty,
    /// The anchor/last id is not in this session.
    Missing { id: String },
    /// The id exists but is not a user message.
    NotUser { field: String, id: String },
    /// `to` precedes `from`.
    Precedes { last: String, anchor: String },
    /// A location switch falls inside the step span.
    SpansLocation,
    /// First recorded start / last recorded end snapshot in the window.
    Steps { from: String, to: String },
}

/// Outcome of `fork_session`: the new row, or why no fork was made.
pub(super) enum ForkOutcome {
    Created(Box<SessionInfo>),
    MissingParent,
    MissingMessage,
    Empty,
}

/// TS `forkTitle`: bump a trailing `(fork #N)`, else append `(fork #1)`.
fn fork_title(title: Option<&str>) -> Option<String> {
    let title = title?;
    if let Some(open) = title.rfind(" (fork #")
        && let Some(number) = title[open + " (fork #".len()..].strip_suffix(')')
        && let Ok(count) = number.parse::<u64>()
    {
        return Some(format!("{} (fork #{}))", &title[..open], count + 1));
    }
    Some(format!("{title} (fork #1)"))
}

/// One mutable-fields patch (`session.update`): each present field replaces the
/// stored value; `None` leaves it untouched.
#[derive(Default)]
pub(super) struct SessionPatch {
    pub title: Option<String>,
    pub metadata: Option<opencode_api_types::SessionMetadata>,
    pub permissions: Option<opencode_api_types::PermissionRuleset>,
    pub archived: Option<bool>,
    pub agent: Option<opencode_api_types::AgentID>,
    pub model: Option<opencode_api_types::ModelRef>,
}

/// Creates `directory` (and parents) with private permissions on Unix.
fn create_private_dir(directory: &std::path::Path) -> error::Result<()> {
    #[cfg(unix)]
    {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(directory)?;
    }
    Ok(())
}

/// Creates `path` as a new private file (mode 0600 on Unix).
fn create_private_file(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map(|_| ())
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new().write(true).create_new(true).open(path).map(|_| ())
    }
}

/// Whether an existing file's permissions are private (0600 on Unix).
#[cfg(unix)]
fn private_mode_ok(file: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    file.permissions().mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn private_mode_ok(_file: &std::fs::Metadata) -> bool {
    true
}

impl Store {
    pub(super) fn open() -> error::Result<Self> {
        if let Some(path) = std::env::var_os("OPENCODE_DB") {
            return Self::open_path(Path::new(&path));
        }
        let directory = opencode_local::paths::Paths::from_env()?.data.join("native-preview");
        create_private_dir(&directory)?;
        Self::open_path(&directory.join("sessions.sqlite"))
    }

    fn open_path(path: &Path) -> error::Result<Self> {
        let mut db = if path == Path::new(":memory:") {
            Connection::open_in_memory()?
        } else {
            if path.as_os_str().is_empty() {
                bail!("OPENCODE_DB must not be empty");
            }
            // Session text is private even when the caller chooses a path in a shared directory.
            match create_private_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let file = std::fs::symlink_metadata(path)?;
                    if !file.is_file() || !private_mode_ok(&file) {
                        bail!("Native preview database must be a private regular file (mode 0600)");
                    }
                }
                Err(error) => return Err(error.into()),
            }
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW)?
        };
        db.pragma_update(None, "foreign_keys", true)?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if id != APPLICATION_ID || (version != 1 && version != SCHEMA_VERSION) {
            let occupied: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master)", [], |row| row.get(0))?;
            if id != 0 || version != 0 || occupied {
                bail!("Refusing to open a database not owned by this native preview");
            }
            tx.execute_batch(
                "CREATE TABLE session_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    info TEXT NOT NULL
                );
                CREATE TABLE session_inbox (
                    seq INTEGER PRIMARY KEY,
                    id TEXT NOT NULL UNIQUE,
                    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
                    data TEXT NOT NULL
                );
                CREATE INDEX session_inbox_order ON session_inbox(session_id, seq);
                CREATE TABLE session_message (
                    seq INTEGER PRIMARY KEY,
                    id TEXT NOT NULL UNIQUE,
                    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
                    data TEXT NOT NULL
                );
                CREATE INDEX session_message_order ON session_message(session_id, seq);
                CREATE TABLE project (
                    id TEXT PRIMARY KEY NOT NULL,
                    canonical TEXT NOT NULL,
                    vcs TEXT,
                    name TEXT,
                    icon_url TEXT,
                    icon_url_override TEXT,
                    icon_color TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    time_active INTEGER NOT NULL,
                    time_archived INTEGER,
                    sandboxes TEXT NOT NULL DEFAULT '[]',
                    commands TEXT
                );
                CREATE TABLE instruction_entry (
                    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
                    key TEXT NOT NULL,
                    value TEXT,
                    removed INTEGER NOT NULL DEFAULT 0,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    PRIMARY KEY (session_id, key)
                );
                CREATE TABLE env_secret (
                    id TEXT PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    project_id TEXT,
                    value TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(scope_key, name)
                );
                CREATE TABLE blob_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    session_id TEXT,
                    hash TEXT NOT NULL,
                    mime TEXT NOT NULL,
                    bytes INTEGER NOT NULL,
                    name TEXT,
                    width INTEGER,
                    height INTEGER,
                    duration_ms INTEGER,
                    metadata TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE credential (
                    id TEXT PRIMARY KEY NOT NULL,
                    integration_id TEXT,
                    label TEXT NOT NULL,
                    value TEXT NOT NULL,
                    connector_id TEXT,
                    method_id TEXT,
                    active INTEGER,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE worktree (
                    project_id TEXT NOT NULL,
                    directory TEXT NOT NULL,
                    strategy TEXT,
                    time_created INTEGER NOT NULL,
                    PRIMARY KEY (project_id, directory)
                );
                CREATE TABLE automation (
                    id TEXT PRIMARY KEY NOT NULL,
                    info TEXT NOT NULL,
                    time_created INTEGER NOT NULL
                );
                CREATE TABLE space (
                    space TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value TEXT,
                    revision INTEGER NOT NULL,
                    PRIMARY KEY (space, key)
                );
                CREATE TABLE permission_saved (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(project_id, action, resource)
                );
                CREATE TABLE artifact_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    session_id TEXT,
                    directory TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    title TEXT NOT NULL,
                    entry TEXT NOT NULL,
                    url TEXT NOT NULL,
                    visibility TEXT,
                    destination TEXT,
                    manifest TEXT NOT NULL,
                    receipt TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE INDEX artifact_project_idx ON artifact_v2(project_id, time_updated);
                CREATE TABLE IF NOT EXISTS machine_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    key TEXT,
                    invite_hash TEXT,
                    invite_expires INTEGER,
                    invite_replace INTEGER NOT NULL DEFAULT 0
                );",
            )?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        } else if version == 1 {
            // v1 databases have no project table yet; add it without touching session rows.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS project (
                    id TEXT PRIMARY KEY NOT NULL,
                    canonical TEXT NOT NULL,
                    vcs TEXT,
                    name TEXT,
                    icon_url TEXT,
                    icon_url_override TEXT,
                    icon_color TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    time_active INTEGER NOT NULL,
                    time_archived INTEGER,
                    sandboxes TEXT NOT NULL DEFAULT '[]',
                    commands TEXT
                );
                CREATE TABLE IF NOT EXISTS instruction_entry (
                    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
                    key TEXT NOT NULL,
                    value TEXT,
                    removed INTEGER NOT NULL DEFAULT 0,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    PRIMARY KEY (session_id, key)
                );
                CREATE TABLE IF NOT EXISTS env_secret (
                    id TEXT PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    project_id TEXT,
                    value TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(scope_key, name)
                );
                CREATE TABLE IF NOT EXISTS blob_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    session_id TEXT,
                    hash TEXT NOT NULL,
                    mime TEXT NOT NULL,
                    bytes INTEGER NOT NULL,
                    name TEXT,
                    width INTEGER,
                    height INTEGER,
                    duration_ms INTEGER,
                    metadata TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS credential (
                    id TEXT PRIMARY KEY NOT NULL,
                    integration_id TEXT,
                    label TEXT NOT NULL,
                    value TEXT NOT NULL,
                    connector_id TEXT,
                    method_id TEXT,
                    active INTEGER,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS worktree (
                    project_id TEXT NOT NULL,
                    directory TEXT NOT NULL,
                    strategy TEXT,
                    time_created INTEGER NOT NULL,
                    PRIMARY KEY (project_id, directory)
                );
                CREATE TABLE IF NOT EXISTS automation (
                    id TEXT PRIMARY KEY NOT NULL,
                    info TEXT NOT NULL,
                    time_created INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS space (
                    space TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value TEXT,
                    revision INTEGER NOT NULL,
                    PRIMARY KEY (space, key)
                );
                CREATE TABLE IF NOT EXISTS permission_saved (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(project_id, action, resource)
                );
                CREATE TABLE IF NOT EXISTS artifact_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    session_id TEXT,
                    directory TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    title TEXT NOT NULL,
                    entry TEXT NOT NULL,
                    url TEXT NOT NULL,
                    visibility TEXT,
                    destination TEXT,
                    manifest TEXT NOT NULL,
                    receipt TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS artifact_project_idx ON artifact_v2(project_id, time_updated);
                CREATE TABLE IF NOT EXISTS machine_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    key TEXT,
                    invite_hash TEXT,
                    invite_expires INTEGER,
                    invite_replace INTEGER NOT NULL DEFAULT 0
                );",
            )?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        } else {
            // Existing v2 databases predate instruction_entry/env_secret; add without touching rows.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS instruction_entry (
                    session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
                    key TEXT NOT NULL,
                    value TEXT,
                    removed INTEGER NOT NULL DEFAULT 0,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    PRIMARY KEY (session_id, key)
                );
                CREATE TABLE IF NOT EXISTS env_secret (
                    id TEXT PRIMARY KEY NOT NULL,
                    name TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    project_id TEXT,
                    value TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(scope_key, name)
                );
                CREATE TABLE IF NOT EXISTS blob_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    session_id TEXT,
                    hash TEXT NOT NULL,
                    mime TEXT NOT NULL,
                    bytes INTEGER NOT NULL,
                    name TEXT,
                    width INTEGER,
                    height INTEGER,
                    duration_ms INTEGER,
                    metadata TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS credential (
                    id TEXT PRIMARY KEY NOT NULL,
                    integration_id TEXT,
                    label TEXT NOT NULL,
                    value TEXT NOT NULL,
                    connector_id TEXT,
                    method_id TEXT,
                    active INTEGER,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS worktree (
                    project_id TEXT NOT NULL,
                    directory TEXT NOT NULL,
                    strategy TEXT,
                    time_created INTEGER NOT NULL,
                    PRIMARY KEY (project_id, directory)
                );
                CREATE TABLE IF NOT EXISTS permission_saved (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    action TEXT NOT NULL,
                    resource TEXT NOT NULL,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL,
                    UNIQUE(project_id, action, resource)
                );
                CREATE TABLE IF NOT EXISTS automation (
                    id TEXT PRIMARY KEY NOT NULL,
                    info TEXT NOT NULL,
                    time_created INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS artifact_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL,
                    session_id TEXT,
                    directory TEXT NOT NULL,
                    provider TEXT NOT NULL,
                    title TEXT NOT NULL,
                    entry TEXT NOT NULL,
                    url TEXT NOT NULL,
                    visibility TEXT,
                    destination TEXT,
                    manifest TEXT NOT NULL,
                    receipt TEXT,
                    time_created INTEGER NOT NULL,
                    time_updated INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS artifact_project_idx ON artifact_v2(project_id, time_updated);
                CREATE TABLE IF NOT EXISTS machine_v2 (
                    id TEXT PRIMARY KEY NOT NULL,
                    key TEXT,
                    invite_hash TEXT,
                    invite_expires INTEGER,
                    invite_replace INTEGER NOT NULL DEFAULT 0
                );",
            )?;
        }
        tx.commit()?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> error::Result<T> + Send + 'static,
    ) -> error::Result<T> {
        // Wait for the connection on Tokio; only the SQLite operation takes a blocking thread.
        let mut db = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || f(&mut db)).await?
    }

    pub(super) async fn get(&self, id: &str) -> error::Result<Option<SessionInfo>> {
        let id = id.to_owned();
        self.run(move |db| read_session(db, &id)).await
    }

    /// Earliest user/assistant message time (`SessionStats.get` default `from`).
    pub(super) async fn stats_min_time(&self, project_id: Option<&str>, to: f64) -> error::Result<Option<f64>> {
        let project_id = project_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let sql = "SELECT min(json_extract(m.data, '$.time.created')) FROM session_message m JOIN session_v2 s ON s.id = m.session_id \
                WHERE json_extract(m.data, '$.type') IN ('user', 'assistant') \
                AND json_extract(m.data, '$.time.created') < ?1 \
                AND (json_extract(s.info, '$.fork.sessionID') IS NULL OR json_extract(m.data, '$.time.created') >= json_extract(s.info, '$.time.created')) \
                AND (?2 IS NULL OR json_extract(s.info, '$.projectID') = ?2)";
            let value: Option<f64> = db.query_row(sql, params![to, project_id], |row| row.get(0))?;
            Ok(value)
        })
        .await
    }

    /// Message rows in `[from, to)` for session stats.
    pub(super) async fn stats_rows(
        &self,
        project_id: Option<&str>,
        from: f64,
        to: f64,
    ) -> error::Result<Vec<StatsRow>> {
        let project_id = project_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let sql = "SELECT m.session_id, json_extract(s.info, '$.parentID'), \
                json_extract(m.data, '$.type'), json_extract(m.data, '$.time.created'), \
                json_extract(m.data, '$.model.providerID'), json_extract(m.data, '$.model.id'), json_extract(m.data, '$.model.variant'), \
                coalesce(json_extract(m.data, '$.tokens.input'), 0), coalesce(json_extract(m.data, '$.tokens.output'), 0), \
                coalesce(json_extract(m.data, '$.tokens.reasoning'), 0), coalesce(json_extract(m.data, '$.tokens.cache.read'), 0), \
                coalesce(json_extract(m.data, '$.tokens.cache.write'), 0), coalesce(json_extract(m.data, '$.cost'), 0) \
                FROM session_message m JOIN session_v2 s ON s.id = m.session_id \
                WHERE json_extract(m.data, '$.type') IN ('user', 'assistant') \
                AND json_extract(m.data, '$.time.created') >= ?1 AND json_extract(m.data, '$.time.created') < ?2 \
                AND (json_extract(s.info, '$.fork.sessionID') IS NULL OR json_extract(m.data, '$.time.created') >= json_extract(s.info, '$.time.created')) \
                AND (?3 IS NULL OR json_extract(s.info, '$.projectID') = ?3) \
                ORDER BY json_extract(m.data, '$.time.created') ASC";
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query(params![from, to, project_id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let kind: String = row.get(2)?;
                result.push(StatsRow {
                    session_id: row.get(0)?,
                    parent_id: row.get(1)?,
                    is_user: kind == "user",
                    time_created: row.get(3)?,
                    provider_id: row.get(4)?,
                    model_id: row.get(5)?,
                    variant: row.get(6)?,
                    input: row.get(7)?,
                    output: row.get(8)?,
                    reasoning: row.get(9)?,
                    cache_read: row.get(10)?,
                    cache_write: row.get(11)?,
                    cost: row.get(12)?,
                });
            }
            Ok(result)
        })
        .await
    }

    /// Tool calls in `[from, to)` from assistant `content` items (the preview's
    /// tool parts; TS also unions `SessionPartTable` rows which the preview
    /// does not store separately).
    pub(super) async fn stats_tool_rows(
        &self,
        project_id: Option<&str>,
        from: f64,
        to: f64,
    ) -> error::Result<Vec<StatsToolRow>> {
        let project_id = project_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let sql = "SELECT json_extract(content.value, '$.name'), json_extract(content.value, '$.state.status'), \
                CASE WHEN json_extract(content.value, '$.time.completed') IS NULL THEN NULL \
                ELSE json_extract(content.value, '$.time.completed') - coalesce(json_extract(content.value, '$.time.ran'), json_extract(content.value, '$.time.created')) END \
                FROM session_message m JOIN session_v2 s ON s.id = m.session_id, json_each(m.data, '$.content') AS content \
                WHERE json_extract(m.data, '$.type') = 'assistant' \
                AND json_extract(m.data, '$.time.created') >= ?1 AND json_extract(m.data, '$.time.created') < ?2 \
                AND (json_extract(s.info, '$.fork.sessionID') IS NULL OR json_extract(m.data, '$.time.created') >= json_extract(s.info, '$.time.created')) \
                AND json_array_length(m.data, '$.content') > 0 \
                AND json_extract(content.value, '$.type') = 'tool' \
                AND (?3 IS NULL OR json_extract(s.info, '$.projectID') = ?3)";
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query(params![from, to, project_id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(StatsToolRow { name: row.get(0)?, status: row.get(1)?, duration: row.get(2)? });
            }
            Ok(result)
        })
        .await
    }

    /// Apply one mutable-fields patch (`Session.update` projection): present
    /// fields replace the stored values; metadata keeps any experimental cwd,
    /// agent selection also stamps `updated`. Returns the stored row, or `None`
    /// when the session does not exist.
    pub(super) async fn update_session(
        &self,
        session_id: &str,
        patch: SessionPatch,
    ) -> error::Result<Option<SessionInfo>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            if let Some(title) = patch.title.clone() {
                let now = now_ms() as f64;
                session.title = Some(title);
                session.time.updated = now;
            }
            if let Some(metadata) = patch.metadata {
                session.metadata = Some(merged_metadata(session.metadata.as_ref(), metadata));
                session.time.updated = now_ms() as f64;
            }
            if let Some(permissions) = patch.permissions.clone() {
                session.permissions = Some(permissions);
                session.time.updated = now_ms() as f64;
            }
            if let Some(archived) = patch.archived {
                let now = now_ms() as f64;
                session.time.archived = archived.then_some(now);
                session.time.updated = now;
            }
            if let Some(agent) = patch.agent.clone() {
                session.agent = Some(agent);
                session.time.updated = now_ms() as f64;
            }
            if let Some(model) = patch.model.clone() {
                session.model = Some(model);
                session.time.updated = now_ms() as f64;
            }
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(session))
        })
        .await
    }

    /// Delete one session and (recursively) its children (`Session.remove`):
    /// parent first, then each child, matching TS order. Returns `false` when
    /// the session does not exist. Inbox/messages cascade via foreign keys.
    pub(super) async fn remove_session(&self, session_id: &str) -> error::Result<bool> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_none() {
                return Ok(false);
            }
            let mut queue = vec![session_id.clone()];
            let mut order = Vec::new();
            while let Some(id) = queue.pop() {
                order.push(id.clone());
                let mut statement = tx
                    .prepare("SELECT id FROM session_v2 WHERE json_extract(info, '$.parentID') = ?1 ORDER BY id ASC")?;
                let mut rows = statement.query([&id])?;
                while let Some(row) = rows.next()? {
                    let child: String = row.get(0)?;
                    queue.push(child);
                }
            }
            drop(queue);
            for id in &order {
                tx.execute("DELETE FROM session_v2 WHERE id = ?1", [id])?;
            }
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// The agent of the most recent assistant step, like TS
    /// `SessionStore.lastAssistantAfter` (used as the current agent when the
    /// session row has none). `None` when the session is missing or has no
    /// assistant message yet.
    pub(super) async fn last_assistant_agent(
        &self,
        id: &str,
    ) -> error::Result<Option<Option<opencode_api_types::AgentID>>> {
        let id = id.to_owned();
        self.run(move |db| {
            if read_session(db, &id)?.is_none() {
                return Ok(None);
            }
            let data: Option<String> = db
                .query_row(
                    "SELECT data FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'assistant' ORDER BY seq DESC LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            match data {
                Some(data) => {
                    let message: SessionMessageInfo = serde_json::from_str(&data)?;
                    match message {
                        SessionMessageInfo::Assistant(assistant) => Ok(Some(Some(assistant.agent))),
                        _ => Ok(Some(None)),
                    }
                }
                None => Ok(Some(None)),
            }
        })
        .await
    }

    /// List sessions like TS `SessionStore.list`: order by `time.updated` (then
    /// id) in the effective direction (a `previous` anchor flips it), with the
    /// direction reversing the page rows afterwards. Filters: directory,
    /// project (+subpath), title GLOB search, parent, archived. `limit` bounds
    /// the page.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn list_sessions(
        &self,
        limit: usize,
        order: Option<&str>,
        search: Option<&str>,
        parent_id: Option<Option<&str>>,
        archived: Option<bool>,
        directory: Option<&str>,
        project: Option<&str>,
        subpath: Option<&str>,
        anchor: Option<(&str, f64, &str)>,
    ) -> error::Result<Vec<SessionInfo>> {
        let order = order.map(ToOwned::to_owned);
        let search = search.map(ToOwned::to_owned);
        let parent_id = parent_id.map(|value| value.map(ToOwned::to_owned));
        let directory = directory.map(ToOwned::to_owned);
        let project = project.map(ToOwned::to_owned);
        let subpath = subpath.map(ToOwned::to_owned);
        let anchor = anchor.map(|(id, time, direction)| (id.to_owned(), time, direction.to_owned()));
        self.run(move |db| {
            let direction = anchor.as_ref().map(|(_, _, d)| d.as_str()).unwrap_or("next");
            let requested = order.as_deref().unwrap_or("desc");
            let effective = if direction == "previous" {
                if requested == "asc" { "desc" } else { "asc" }
            } else {
                requested
            };
            let mut sql = String::from("SELECT info FROM session_v2 WHERE 1 = 1");
            if let Some(directory) = &directory {
                sql.push_str(&format!(" AND json_extract(info, '$.location.directory') = '{directory}'"));
            }
            if let Some(project) = &project {
                sql.push_str(&format!(" AND json_extract(info, '$.projectID') = '{project}'"));
                if let Some(subpath) = &subpath {
                    sql.push_str(&format!(" AND json_extract(info, '$.subpath') = '{subpath}'"));
                }
            }
            if let Some(search) = &search {
                sql.push_str(&format!(" AND json_extract(info, '$.title') GLOB '{pattern}'", pattern = title_glob(search)));
            }
            if let Some(parent) = &parent_id {
                match parent {
                    None => sql.push_str(" AND json_extract(info, '$.parentID') IS NULL"),
                    Some(parent) => sql.push_str(&format!(" AND json_extract(info, '$.parentID') = '{parent}'")),
                }
            }
            if let Some(archived) = archived {
                sql.push_str(if archived {
                    " AND json_extract(info, '$.time.archived') IS NOT NULL"
                } else {
                    " AND json_extract(info, '$.time.archived') IS NULL"
                });
            }
            if let Some((anchor_id, anchor_time, _)) = &anchor {
                let time = *anchor_time as i64;
                if effective == "asc" {
                    sql.push_str(&format!(
                        " AND (json_extract(info, '$.time.updated') > {time} OR (json_extract(info, '$.time.updated') = {time} AND id > '{anchor_id}'))"
                    ));
                } else {
                    sql.push_str(&format!(
                        " AND (json_extract(info, '$.time.updated') < {time} OR (json_extract(info, '$.time.updated') = {time} AND id < '{anchor_id}'))"
                    ));
                }
            }
            sql.push_str(if effective == "asc" {
                " ORDER BY json_extract(info, '$.time.updated') ASC, id ASC"
            } else {
                " ORDER BY json_extract(info, '$.time.updated') DESC, id DESC"
            });
            sql.push_str(&format!(" LIMIT {limit}"));
            let mut statement = db.prepare(&sql)?;
            let mut rows = statement.query([])?;
            let mut result: Vec<SessionInfo> = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
            if direction == "previous" {
                result.reverse();
            }
            Ok(result)
        })
        .await
    }

    /// Fork a session (`Session.fork` projection): create a detached copy with the
    /// parent's location/project/agent/model/metadata/permissions, title from
    /// `forkTitle`, zeroed usage, and the settled messages up to the boundary
    /// copied under event-derived ids. Only settled rows copy (running
    /// assistant/shell/compaction rows stay on the parent); compaction metadata
    /// loses subagent/background lists and rewires `keepID` when copied.
    /// `before = Some(messageID)` copies strictly before it; `None` copies
    /// through the newest message. Returns the new session, `None` when the
    /// parent is missing, `Err(())` sentinel via `ForkOutcome`.
    pub(super) async fn fork_session(
        &self,
        parent_id: &str,
        new_id: &str,
        before: Option<&str>,
    ) -> error::Result<ForkOutcome> {
        let parent_id = parent_id.to_owned();
        let new_id = new_id.to_owned();
        let before = before.map(ToOwned::to_owned);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(parent) = read_session(&tx, &parent_id)? else { return Ok(ForkOutcome::MissingParent) };
            // Boundary message: the `before` id, or the newest message.
            let boundary: Option<(i64, String)> = match &before {
                Some(message_id) => {
                    let row: Option<(i64, String)> = tx
                        .query_row(
                            "SELECT seq, id FROM session_message WHERE session_id = ?1 AND id = ?2",
                            params![parent_id, message_id],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?;
                    match row {
                        Some(value) => Some(value),
                        None => return Ok(ForkOutcome::MissingMessage),
                    }
                }
                None => tx
                    .query_row(
                        "SELECT seq, id FROM session_message WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
                        [&parent_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?,
            };
            let Some((boundary_seq, boundary_id)) = boundary else { return Ok(ForkOutcome::Empty) };
            let copied_seq: Option<i64> = {
                let sql = if before.is_some() {
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT 1"
                } else {
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT 1"
                };
                tx.query_row(sql, params![parent_id, boundary_seq], |row| row.get(0)).optional()?
            };
            let event_prefix = format!("evt_{}", opencode_api::id::ascending());
            let boundary_value = match &before {
                Some(_) => serde_json::json!({ "type": "before", "messageID": boundary_id }),
                None => serde_json::json!({ "type": "through", "messageID": boundary_id }),
            };
            let mut fork = parent.clone();
            fork.id = new_id.clone().into();
            fork.parent_id = None;
            fork.fork = Some(opencode_api_types::SessionInfoFork {
                session_id: parent.id.clone(),
                boundary: serde_json::from_value(boundary_value.clone())?,
            });
            fork.title = fork_title(parent.title.as_deref());
            fork.cost = 0.0;
            fork.tokens = Default::default();
            fork.outcome = None;
            fork.revert = None;
            let now = now_ms() as f64;
            fork.time.created = now;
            fork.time.updated = now;
            fork.time.busy = None;
            fork.time.idle = None;
            fork.time.viewed = None;
            fork.time.archived = None;
            tx.execute(
                "INSERT INTO session_v2 (id, info) VALUES (?1, ?2)",
                params![fork.id.0, serde_json::to_string(&fork)?],
            )?;
            if let Some(limit_seq) = copied_seq {
                let mut statement = tx.prepare(
                    "SELECT seq, id, data FROM session_message WHERE session_id = ?1 AND seq <= ?2 \
                     AND (json_extract(data, '$.type') != 'assistant' OR json_extract(data, '$.time.completed') IS NOT NULL) \
                     AND (json_extract(data, '$.type') != 'shell' OR json_extract(data, '$.status') != 'running') \
                     AND (json_extract(data, '$.type') != 'compaction' OR json_extract(data, '$.status') != 'running') \
                     ORDER BY seq ASC",
                )?;
                let mut rows = statement.query(params![parent_id, limit_seq])?;
                let mut copied: Vec<(i64, String, String)> = Vec::new();
                while let Some(row) = rows.next()? {
                    copied.push((row.get(0)?, row.get(1)?, row.get(2)?));
                }
                drop(rows);
                drop(statement);
                // Map original ids to fork ids for compaction keepID rewiring.
                let seq_of = |message_id: &str| -> Option<i64> {
                    tx.query_row(
                        "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                        params![parent_id, message_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                };
                for (seq, _original_id, data) in &copied {
                    let forked_id = format!("{event_prefix}_{seq}");
                    let mut value: serde_json::Value = serde_json::from_str(data)?;
                    if let Some(object) = value.as_object_mut() {
                        object.insert("id".into(), serde_json::Value::String(forked_id.clone()));
                        if object.get("type").and_then(serde_json::Value::as_str) == Some("compaction")
                            && let Some(metadata) = object.get_mut("metadata").and_then(serde_json::Value::as_object_mut)
                        {
                            let has_lists = metadata.contains_key("subagents") || metadata.contains_key("background");
                            metadata.shift_remove("subagents");
                            metadata.shift_remove("background");
                            let kept_seq = metadata
                                .get("keepID")
                                .and_then(serde_json::Value::as_str)
                                .and_then(|keep_id| {
                                    let kept = seq_of(keep_id)?;
                                    // Only rewire when the kept message was copied.
                                    copied.iter().any(|(s, _, _)| *s == kept).then_some(kept)
                                });
                            match kept_seq {
                                Some(kept) => {
                                    metadata.insert("keepID".into(), serde_json::Value::String(format!("{event_prefix}_{kept}")));
                                }
                                None => {
                                    if has_lists {
                                        metadata.shift_remove("keepID");
                                    }
                                }
                            }
                            if metadata.is_empty() {
                                object.shift_remove("metadata");
                            }
                        }
                    }
                    tx.execute(
                        "INSERT INTO session_message (id, session_id, data) VALUES (?1, ?2, ?3)",
                        params![forked_id, new_id, serde_json::to_string(&value)?],
                    )?;
                }
            }
            tx.commit()?;
            Ok(ForkOutcome::Created(Box::new(fork)))
        })
        .await
    }

    /// Turn-range resolution for `Session.diff` (TS `SessionDiff.turn`): find the
    /// anchor/last user messages, compute the turn window, and read snapshot
    /// refs of the assistant steps inside it. Returns `None` when the session
    /// does not exist; the caller maps the other outcomes to HTTP errors.
    pub(super) async fn diff_range(
        &self,
        session_id: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> error::Result<Option<DiffRange>> {
        let session_id = session_id.to_owned();
        let from = from.map(ToOwned::to_owned);
        let to = to.map(ToOwned::to_owned);
        self.run(move |db| {
            let Some(_session) = read_session(db, &session_id)? else { return Ok(None) };
            let seqs = |kind: &str| -> error::Result<Vec<i64>> {
                let mut statement = db.prepare(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = ?2 ORDER BY seq ASC",
                )?;
                let mut rows = statement.query(params![session_id, kind])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push(row.get::<_, i64>(0)?);
                }
                Ok(out)
            };
            let users = seqs("user")?;
            let markers = seqs("idle")?;
            let resolve = |id: &str| -> error::Result<Option<(String, String, i64)>> {
                let row: Option<(String, String, i64)> = db
                    .query_row(
                        "SELECT id, json_extract(data, '$.type'), seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                        params![session_id, id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                Ok(row)
            };
            let anchor: Option<(String, String, i64)> = match &from {
                Some(id) => match resolve(id)? {
                    Some(row) => {
                        if row.1 != "user" {
                            return Ok(Some(DiffRange::NotUser { field: "from".into(), id: id.clone() }));
                        }
                        Some(row)
                    }
                    None => return Ok(Some(DiffRange::Missing { id: id.clone() })),
                },
                None => {
                    let row: Option<(String, String, i64)> = db
                        .query_row(
                            "SELECT id, json_extract(data, '$.type'), seq FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'user' ORDER BY seq DESC LIMIT 1",
                            [&session_id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .optional()?;
                    row
                }
            };
            let Some(anchor) = anchor else { return Ok(Some(DiffRange::Empty)) };
            let last: (String, String, i64) = match &to {
                Some(id) => match resolve(id)? {
                    Some(row) => {
                        if row.1 != "user" {
                            return Ok(Some(DiffRange::NotUser { field: "to".into(), id: id.clone() }));
                        }
                        row
                    }
                    None => return Ok(Some(DiffRange::Missing { id: id.clone() })),
                },
                None => anchor.clone(),
            };
            if last.2 < anchor.2 {
                return Ok(Some(DiffRange::Precedes { last: last.0.clone(), anchor: anchor.0.clone() }));
            }
            let legacy = markers.is_empty();
            let opened = markers.iter().rev().find(|seq| **seq < anchor.2).copied().unwrap_or(-1);
            let start = if legacy {
                anchor.2
            } else {
                users.iter().copied().find(|seq| *seq > opened).unwrap_or(anchor.2)
            };
            let end: Option<i64> = if legacy {
                users.iter().copied().find(|seq| *seq > last.2)
            } else {
                markers.iter().copied().find(|seq| *seq > last.2)
            };
            let sql = match end {
                Some(end_seq) => format!(
                    "SELECT seq, json_extract(data, '$.snapshot.start'), json_extract(data, '$.snapshot.end'), json_extract(data, '$.time.completed') FROM session_message WHERE session_id = '{session_id}' AND json_extract(data, '$.type') = 'assistant' AND seq > {start} AND seq < {end_seq} ORDER BY seq ASC"
                ),
                None => format!(
                    "SELECT seq, json_extract(data, '$.snapshot.start'), json_extract(data, '$.snapshot.end'), json_extract(data, '$.time.completed') FROM session_message WHERE session_id = '{session_id}' AND json_extract(data, '$.type') = 'assistant' AND seq > {start} ORDER BY seq ASC"
                ),
            };
            type StepRow = (i64, Option<String>, Option<String>, Option<i64>);
            let mut steps: Vec<StepRow> = Vec::new();
            {
                let mut statement = db.prepare(&sql)?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    steps.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
                }
            }
            // Location switches inside the step span reject the range (TS).
            let switches: Vec<i64> = {
                let mut statement = db.prepare(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'location-switched' ORDER BY seq ASC",
                )?;
                let mut rows = statement.query([&session_id])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push(row.get::<_, i64>(0)?);
                }
                out
            };
            if let (Some(first), Some(final_step)) = (steps.first(), steps.last())
                && switches.iter().any(|seq| *seq > first.0 && *seq < final_step.0)
            {
                return Ok(Some(DiffRange::SpansLocation));
            }
            let from = steps.iter().find(|step| step.1.is_some()).and_then(|step| step.1.clone());
            let to = steps.iter().rev().find(|step| step.2.is_some()).and_then(|step| step.2.clone());
            match (from, to) {
                (Some(from), Some(to)) => Ok(Some(DiffRange::Steps { from, to })),
                _ => Ok(Some(DiffRange::Empty)),
            }
        })
        .await
    }

    /// Mark an idle transition viewed (`Session.view`): the watermark only moves
    /// forward to `idle` when `idle` is not newer than the last idle time and
    /// not at/below the current viewed watermark. Returns whether it advanced.
    pub(super) async fn mark_viewed(&self, session_id: &str, idle: f64) -> error::Result<Option<bool>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let Some(last_idle) = session.time.idle else { return Ok(Some(false)) };
            if idle > last_idle {
                return Ok(Some(false));
            }
            if session.time.viewed.is_some_and(|viewed| viewed >= idle) {
                return Ok(Some(false));
            }
            session.time.viewed = Some(idle);
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(true))
        })
        .await
    }

    /// Imported session outcome (`SessionTransfer.import`): conflicts mirror TS
    /// (`ImportConflictError` for an existing session, `MessageConflictError`
    /// for taken/repeated message ids; the destination row is never created on
    /// message conflicts).
    pub(super) async fn import_session(
        &self,
        info: &SessionInfo,
        messages: &[SessionMessageInfo],
        location: opencode_api_types::LocationPublicRef,
        project_id: opencode_api_types::ProjectID,
        subpath: Option<opencode_api_types::RelativePath>,
    ) -> error::Result<ImportOutcome> {
        let info = info.clone();
        let messages: Vec<String> = messages.iter().map(|m| serde_json::to_string(m).unwrap_or_default()).collect();
        let session_id = info.id.0.clone();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_some() {
                return Ok(ImportOutcome::SessionConflict);
            }
            let mut ids: Vec<String> = Vec::new();
            for data in &messages {
                let value: serde_json::Value = serde_json::from_str(data)?;
                let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else { continue };
                ids.push(id.to_owned());
            }
            let mut unique = std::collections::HashSet::new();
            for id in &ids {
                if !unique.insert(id.clone()) {
                    return Ok(ImportOutcome::MessageConflict);
                }
            }
            for id in &ids {
                let taken: bool =
                    tx.query_row("SELECT EXISTS (SELECT 1 FROM session_message WHERE id = ?1)", [id], |row| {
                        row.get(0)
                    })?;
                if taken {
                    return Ok(ImportOutcome::MessageConflict);
                }
            }
            if let Some(parent_id) = &info.parent_id
                && read_session(&tx, &parent_id.0)?.is_none()
            {
                return Ok(ImportOutcome::MissingParent(parent_id.0.clone()));
            }
            let now = now_ms() as f64;
            let mut stored = info.clone();
            stored.location = location;
            stored.project_id = project_id;
            stored.subpath = subpath;
            stored.time.updated = now;
            // busy/idle/viewed/outcome clamp like TS import projection.
            if stored.time.idle.is_none() {
                stored.time.busy = None;
                stored.time.viewed = None;
                stored.outcome = None;
            } else {
                if let (Some(idle), Some(busy)) = (stored.time.idle, stored.time.busy)
                    && busy > idle
                {
                    stored.time.busy = Some(idle);
                }
                if let (Some(idle), Some(viewed)) = (stored.time.idle, stored.time.viewed)
                    && viewed > idle
                {
                    stored.time.viewed = Some(idle);
                }
            }
            tx.execute(
                "INSERT INTO session_v2 (id, info) VALUES (?1, ?2)",
                params![stored.id.0, serde_json::to_string(&stored)?],
            )?;
            for data in &messages {
                let value: serde_json::Value = serde_json::from_str(data)?;
                let Some(id) = value.get("id").and_then(serde_json::Value::as_str) else { continue };
                tx.execute(
                    "INSERT INTO session_message (id, session_id, data) VALUES (?1, ?2, ?3)",
                    params![id, session_id, data],
                )?;
            }
            tx.commit()?;
            Ok(ImportOutcome::Created(Box::new(stored)))
        })
        .await
    }

    /// List non-removed instruction entries for a session, key order (`InstructionEntry.list`).
    pub(super) async fn instruction_list(
        &self,
        session_id: &str,
    ) -> error::Result<Option<Vec<opencode_api_types::InstructionEntryInfo>>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            if read_session(db, &session_id)?.is_none() {
                return Ok(None);
            }
            let mut statement = db.prepare(
                "SELECT key, value FROM instruction_entry WHERE session_id = ?1 AND removed = 0 ORDER BY key ASC",
            )?;
            let mut rows = statement.query([&session_id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let value: Option<String> = row.get(1)?;
                result.push(opencode_api_types::InstructionEntryInfo {
                    key: key.into(),
                    value: value.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(serde_json::Value::Null),
                });
            }
            Ok(Some(result))
        })
        .await
    }

    /// Attach or replace one instruction entry (`InstructionEntry.put`): values
    /// over the byte limit are rejected by the caller; identical live values
    /// are a no-op write, tombstones revive.
    pub(super) async fn instruction_put(
        &self,
        session_id: &str,
        key: &str,
        value: &serde_json::Value,
    ) -> error::Result<bool> {
        let session_id = session_id.to_owned();
        let key = key.to_owned();
        let text = serde_json::to_string(value)?;
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_none() {
                return Ok(false);
            }
            let now = now_ms() as i64;
            tx.execute(
                "INSERT INTO instruction_entry (session_id, key, value, removed, time_created, time_updated) VALUES (?1, ?2, ?3, 0, ?4, ?4) \
                 ON CONFLICT(session_id, key) DO UPDATE SET value = excluded.value, removed = 0, time_updated = excluded.time_updated \
                 WHERE instruction_entry.removed = 1 OR instruction_entry.value IS NOT ?3",
                params![session_id, key, text, now],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Tombstone one instruction entry (`InstructionEntry.remove`).
    pub(super) async fn instruction_remove(&self, session_id: &str, key: &str) -> error::Result<bool> {
        let session_id = session_id.to_owned();
        let key = key.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_none() {
                return Ok(false);
            }
            tx.execute(
                "UPDATE instruction_entry SET value = NULL, removed = 1, time_updated = ?3 WHERE session_id = ?1 AND key = ?2 AND removed = 0",
                params![session_id, key, now_ms() as i64],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// List env secrets (`EnvSecret.list`): scope/project filters, ordered by
    /// name, scope, creation. Values are never returned.
    pub(super) async fn secret_list(
        &self,
        scope: Option<&str>,
        project_id: Option<&str>,
    ) -> error::Result<Vec<opencode_api_types::EnvSecretSummary>> {
        let scope = scope.map(ToOwned::to_owned);
        let project_id = project_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let sql = match (scope.as_deref(), project_id.as_deref()) {
                (Some("global"), _) => {
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret WHERE scope = 'global' ORDER BY name ASC, scope ASC, time_created ASC"
                }
                (Some("project"), Some(pid)) => {
                    let _ = pid;
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret WHERE scope = 'project' AND project_id = ?1 ORDER BY name ASC, scope ASC, time_created ASC"
                }
                (Some("project"), None) => {
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret WHERE scope = 'project' ORDER BY name ASC, scope ASC, time_created ASC"
                }
                (None, Some(pid)) => {
                    let _ = pid;
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret WHERE (scope = 'global' AND project_id IS NULL) OR (scope = 'project' AND project_id = ?1) ORDER BY name ASC, scope ASC, time_created ASC"
                }
                (None, None) => {
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret ORDER BY name ASC, scope ASC, time_created ASC"
                }
                _ => {
                    "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret ORDER BY name ASC, scope ASC, time_created ASC"
                }
            };
            let mut statement = db.prepare(sql)?;
            let mut rows = match project_id.as_deref() {
                Some(pid) if scope.as_deref() != Some("global") => statement.query([pid])?,
                _ => statement.query([])?,
            };
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(opencode_api_types::EnvSecretSummary {
                    id: row.get::<_, String>(0)?.into(),
                    name: row.get::<_, String>(1)?.into(),
                    scope: row.get::<_, String>(2)?.as_str().into(),
                    project_id: row.get::<_, Option<String>>(3)?.map(Into::into),
                    time_created: row.get(4)?,
                    time_updated: row.get(5)?,
                });
            }
            Ok(result)
        })
        .await
    }

    /// Store one env secret (`EnvSecret.set` upsert by scope_key+name).
    pub(super) async fn secret_set(
        &self,
        id: &str,
        name: &str,
        scope: &str,
        project_id: Option<&str>,
        value: &str,
    ) -> error::Result<Option<opencode_api_types::EnvSecretSummary>> {
        let id = id.to_owned();
        let name = name.to_owned();
        let scope = scope.to_owned();
        let project_id = project_id.map(ToOwned::to_owned);
        let value = value.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if scope == "project" {
                let pid = project_id.as_deref().unwrap_or("");
                let exists: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM project WHERE id = ?1)",
                    [pid],
                    |row| row.get(0),
                )?;
                if !exists {
                    tx.rollback()?;
                    return Ok(None);
                }
            }
            let now = now_ms() as i64;
            let scope_key = if scope == "global" {
                "global".to_owned()
            } else {
                format!("project:{}", project_id.as_deref().unwrap_or(""))
            };
            tx.execute(
                "INSERT INTO env_secret (id, name, scope, scope_key, project_id, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7) \
                 ON CONFLICT(scope_key, name) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated",
                params![id, name, scope, scope_key, project_id, value, now],
            )?;
            let row: (String, String, String, Option<String>, i64, i64) = tx.query_row(
                "SELECT id, name, scope, project_id, time_created, time_updated FROM env_secret WHERE scope_key = ?1 AND name = ?2",
                params![scope_key, name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )?;
            tx.commit()?;
            Ok(Some(opencode_api_types::EnvSecretSummary {
                id: row.0.into(),
                name: row.1.into(),
                scope: row.2.as_str().into(),
                project_id: row.3.map(Into::into),
                time_created: row.4,
                time_updated: row.5,
            }))
        })
        .await
    }

    /// Delete one env secret (`EnvSecret.remove`).
    pub(super) async fn secret_remove(&self, name: &str, scope: &str, project_id: Option<&str>) -> error::Result<()> {
        let name = name.to_owned();
        let scope = scope.to_owned();
        let project_id = project_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let scope_key = if scope == "global" {
                "global".to_owned()
            } else {
                format!("project:{}", project_id.as_deref().unwrap_or(""))
            };
            tx.execute("DELETE FROM env_secret WHERE scope_key = ?1 AND name = ?2", params![scope_key, name])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Insert one blob row (`BlobStore.write` persistence half).
    pub(super) async fn blob_insert(&self, row: &BlobRow) -> error::Result<()> {
        let row = row.clone();
        self.run(move |db| {
            db.execute(
                "INSERT INTO blob_v2 (id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    row.id, row.session_id, row.hash, row.mime, row.bytes as i64, row.name, row.width, row.height,
                    row.duration_ms, row.metadata, row.time_created as i64, row.time_updated as i64
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub(super) async fn blob_get(&self, id: &str) -> error::Result<Option<BlobRow>> {
        let id = id.to_owned();
        self.run(move |db| blob_row(db, &id)).await
    }

    /// List blobs newest first with TS cursor semantics (`BlobStore.list`).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn blob_list(
        &self,
        session_id: Option<&str>,
        mime: Option<&str>,
        limit: usize,
        anchor: Option<(&str, f64, &str)>,
    ) -> error::Result<Vec<BlobRow>> {
        let session_id = session_id.map(ToOwned::to_owned);
        let mime = mime.map(ToOwned::to_owned);
        let anchor = anchor.map(|(id, time, direction)| (id.to_owned(), time, direction.to_owned()));
        self.run(move |db| {
            let direction = anchor.as_ref().map(|(_, _, d)| d.as_str()).unwrap_or("next");
            let previous = direction == "previous";
            let mut sql = String::from(
                "SELECT id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated FROM blob_v2 WHERE 1 = 1",
            );
            if let Some(session_id) = &session_id {
                sql.push_str(&format!(" AND session_id = '{session_id}'"));
            }
            if let Some(mime) = &mime {
                sql.push_str(&format!(" AND substr(mime, 1, {}) = '{mime}'", mime.len()));
            }
            if let Some((anchor_id, anchor_time, _)) = &anchor {
                let time = *anchor_time as i64;
                if previous {
                    sql.push_str(&format!(
                        " AND (time_created > {time} OR (time_created = {time} AND id < '{anchor_id}'))"
                    ));
                } else {
                    sql.push_str(&format!(
                        " AND (time_created < {time} OR (time_created = {time} AND id > '{anchor_id}'))"
                    ));
                }
            }
            sql.push_str(if previous {
                " ORDER BY time_created ASC, id DESC"
            } else {
                " ORDER BY time_created DESC, id ASC"
            });
            sql.push_str(&format!(" LIMIT {limit}"));
            let mut statement = db.prepare(&sql)?;
            let mut rows = statement.query([])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(read_blob_row(row)?);
            }
            if previous {
                result.reverse();
            }
            Ok(result)
        })
        .await
    }

    /// Update name/metadata (`BlobStore.update`); returns the updated row.
    pub(super) async fn blob_update(
        &self,
        id: &str,
        name: Option<Option<String>>,
        metadata: Option<Option<String>>,
    ) -> error::Result<Option<BlobRow>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut row) = blob_row(&tx, &id)? else { return Ok(None) };
            if let Some(next) = &name {
                row.name.clone_from(next);
            }
            if let Some(next) = &metadata {
                row.metadata.clone_from(next);
            }
            row.time_updated = now_ms() as f64;
            tx.execute(
                "UPDATE blob_v2 SET name = ?1, metadata = ?2, time_updated = ?3 WHERE id = ?4",
                params![row.name, row.metadata, row.time_updated as i64, id],
            )?;
            tx.commit()?;
            Ok(Some(row))
        })
        .await
    }

    /// Remove one blob row if unreferenced; returns its hash.
    pub(super) async fn blob_remove(&self, id: &str) -> error::Result<Option<String>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(row) = blob_row(&tx, &id)? else { return Ok(None) };
            tx.execute("DELETE FROM blob_v2 WHERE id = ?1", [&id])?;
            tx.commit()?;
            Ok(Some(row.hash))
        })
        .await
    }

    /// Whether any other blob row shares this content hash.
    pub(super) async fn blob_hash_shared(&self, hash: &str) -> error::Result<bool> {
        let hash = hash.to_owned();
        self.run(move |db| {
            Ok(db.query_row("SELECT EXISTS (SELECT 1 FROM blob_v2 WHERE hash = ?1)", [&hash], |row| {
                row.get::<_, bool>(0)
            })?)
        })
        .await
    }

    /// Saved permissions for one project (`PermissionSaved.list` order: insert).
    pub(super) async fn permission_saved_list(
        &self,
        project_id: &str,
    ) -> error::Result<Vec<opencode_api_types::PermissionSavedInfo>> {
        let project_id = project_id.to_owned();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT id, project_id, action, resource, time_created, time_updated FROM permission_saved WHERE project_id = ?1 ORDER BY rowid ASC",
            )?;
            let mut rows = statement.query([&project_id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(opencode_api_types::PermissionSavedInfo {
                    id: row.get::<_, String>(0)?.into(),
                    project_id: row.get::<_, String>(1)?.into(),
                    action: row.get(2)?,
                    resource: row.get(3)?,
                    time: opencode_api_types::BlobImageTime {
                        created: row.get::<_, i64>(4)? as f64,
                        updated: row.get::<_, i64>(5)? as f64,
                    },
                });
            }
            Ok(result)
        })
        .await
    }

    /// Insert saved permissions, skipping duplicates (`PermissionSaved.add`).
    pub(super) async fn permission_saved_add(
        &self,
        project_id: &str,
        action: &str,
        resources: &[String],
    ) -> error::Result<()> {
        let project_id = project_id.to_owned();
        let action = action.to_owned();
        let resources = resources.to_vec();
        if resources.is_empty() {
            return Ok(());
        }
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_ms() as i64;
            for resource in &resources {
                let id = format!("psv_{}", opencode_api::id::ascending());
                tx.execute(
                    "INSERT OR IGNORE INTO permission_saved (id, project_id, action, resource, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, project_id, action, resource, now, now],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Update one saved permission; `Conflict` when another row in the project
    /// already has the same action+resource, `None` when missing.
    pub(super) async fn permission_saved_update(
        &self,
        id: &str,
        action: Option<&str>,
        resource: Option<&str>,
    ) -> error::Result<Result<opencode_api_types::PermissionSavedInfo, PermissionSavedOutcome>> {
        let id = id.to_owned();
        let action = action.map(ToOwned::to_owned);
        let resource = resource.map(ToOwned::to_owned);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<(String, String, String, i64)> = tx
                .query_row(
                    "SELECT project_id, action, resource, time_created FROM permission_saved WHERE id = ?1",
                    [&id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((project_id, current_action, current_resource, created)) = current else {
                return Ok(Err(PermissionSavedOutcome::Missing));
            };
            let next_action = action.unwrap_or(current_action);
            let next_resource = resource.unwrap_or(current_resource);
            let clash: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM permission_saved WHERE project_id = ?1 AND action = ?2 AND resource = ?3 AND id != ?4)",
                params![project_id, next_action, next_resource, id],
                |row| row.get(0),
            )?;
            if clash {
                return Ok(Err(PermissionSavedOutcome::Conflict {
                    id: id.clone(),
                    action: next_action,
                    resource: next_resource,
                }));
            }
            let now = now_ms() as i64;
            tx.execute(
                "UPDATE permission_saved SET action = ?1, resource = ?2, time_updated = ?3 WHERE id = ?4",
                params![next_action, next_resource, now, id],
            )?;
            tx.commit()?;
            Ok(Ok(opencode_api_types::PermissionSavedInfo {
                id: id.into(),
                project_id: project_id.into(),
                action: next_action,
                resource: next_resource,
                time: opencode_api_types::BlobImageTime { created: created as f64, updated: now as f64 },
            }))
        })
        .await
    }

    /// Delete one saved permission (`PermissionSaved.remove`: no-op when missing).
    /// Returns the removed row's `created` stamp so callers can rebuild `time`.
    pub(super) async fn permission_saved_remove(&self, id: &str) -> error::Result<Option<(i64, i64)>> {
        let id = id.to_owned();
        self.run(move |db| {
            let row: Option<(i64, i64)> = db
                .query_row("SELECT time_created, time_updated FROM permission_saved WHERE id = ?1", [&id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            db.execute("DELETE FROM permission_saved WHERE id = ?1", [&id])?;
            Ok(row)
        })
        .await
    }

    /// Space epoch (`SpaceRows.epoch`): created once in the meta space.
    pub(super) async fn space_epoch(&self) -> error::Result<String> {
        self.run(|db| {
            let existing: Option<String> = db
                .query_row("SELECT value FROM space WHERE space = '' AND key = 'epoch'", [], |row| row.get(0))
                .optional()?
                .flatten();
            if let Some(epoch) = existing {
                return Ok(epoch);
            }
            let epoch = format!("epoch_{}", opencode_api::id::ascending());
            db.execute(
                "INSERT OR IGNORE INTO space (space, key, value, revision) VALUES ('', 'epoch', ?1, 0)",
                [&epoch],
            )?;
            let stored: String =
                db.query_row("SELECT value FROM space WHERE space = '' AND key = 'epoch'", [], |row| row.get(0))?;
            Ok(stored)
        })
        .await
    }

    /// Replace the space epoch (`SpaceRows.resetEpoch`).
    pub(super) async fn space_reset_epoch(&self) -> error::Result<String> {
        let epoch = format!("epoch_{}", opencode_api::id::ascending());
        let epoch_clone = epoch.clone();
        self.run(move |db| {
            db.execute(
                "INSERT INTO space (space, key, value, revision) VALUES ('', 'epoch', ?1, 0) ON CONFLICT(space, key) DO UPDATE SET value = excluded.value",
                [&epoch_clone],
            )?;
            Ok(epoch)
        })
        .await
    }

    /// Highest revision in a space (0 before its first write).
    pub(super) async fn space_head(&self, space: &str) -> error::Result<i64> {
        let space = space.to_owned();
        self.run(move |db| {
            let head: Option<i64> = db
                .query_row("SELECT max(revision) FROM space WHERE space = ?1", [&space], |row| row.get(0))
                .optional()?
                .flatten();
            Ok(head.unwrap_or(0))
        })
        .await
    }

    /// Highest purged revision (floor) of a space.
    pub(super) async fn space_floor(&self, space: &str) -> error::Result<i64> {
        let key = format!("floor:{space}");
        self.run(move |db| {
            let value: Option<String> = db
                .query_row("SELECT value FROM space WHERE space = '' AND key = ?1", [&key], |row| row.get(0))
                .optional()?
                .flatten();
            Ok(value.and_then(|text| text.parse().ok()).unwrap_or(0))
        })
        .await
    }

    /// Rows after `since` in revision order (`SpaceRows.read` delta/live union subset).
    pub(super) async fn space_rows_after(
        &self,
        space: &str,
        since: i64,
        limit: usize,
    ) -> error::Result<Vec<(String, Option<String>, i64)>> {
        let space = space.to_owned();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT key, value, revision FROM space WHERE space = ?1 AND revision > ?2 ORDER BY revision ASC LIMIT ?3",
            )?;
            let mut rows = statement.query(params![space, since, limit as i64])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push((row.get(0)?, row.get(1)?, row.get(2)?));
            }
            Ok(out)
        })
        .await
    }

    /// Live rows with revision in `(since, until]` for snapshot pages.
    pub(super) async fn space_live_rows(
        &self,
        space: &str,
        since: i64,
        until: i64,
        limit: usize,
    ) -> error::Result<Vec<(String, String, i64)>> {
        let space = space.to_owned();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT key, value, revision FROM space WHERE space = ?1 AND value IS NOT NULL AND revision > ?2 AND revision <= ?3 ORDER BY revision ASC LIMIT ?4",
            )?;
            let mut rows = statement.query(params![space, since, until, limit as i64])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push((row.get(0)?, row.get(1)?, row.get(2)?));
            }
            Ok(out)
        })
        .await
    }

    /// Apply space changes in one transaction (`SpaceRows.write`).
    pub(super) async fn space_write(
        &self,
        changes: &[(String, String, Option<String>)],
    ) -> error::Result<Vec<(String, String, Option<String>, i64)>> {
        let changes = changes.to_vec();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut written = Vec::new();
            for (space, key, value) in &changes {
                match value {
                    Some(text) => {
                        let revision: i64 = tx.query_row(
                            "SELECT coalesce(max(revision), 0) + 1 FROM space WHERE space = ?1",
                            [space],
                            |row| row.get(0),
                        )?;
                        tx.execute(
                            "INSERT INTO space (space, key, value, revision) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(space, key) DO UPDATE SET value = excluded.value, revision = excluded.revision",
                            params![space, key, text, revision],
                        )?;
                        written.push((space.clone(), key.clone(), Some(text.clone()), revision));
                    }
                    None => {
                        let existing: Option<String> = tx
                            .query_row(
                                "SELECT value FROM space WHERE space = ?1 AND key = ?2",
                                params![space, key],
                                |row| row.get(0),
                            )
                            .optional()?
                            .flatten();
                        if existing.is_some() {
                            let revision: i64 = tx.query_row(
                                "SELECT coalesce(max(revision), 0) + 1 FROM space WHERE space = ?1",
                                [space],
                                |row| row.get(0),
                            )?;
                            tx.execute(
                                "UPDATE space SET value = NULL, revision = ?3 WHERE space = ?1 AND key = ?2",
                                params![space, key, revision],
                            )?;
                            written.push((space.clone(), key.clone(), None, revision));
                        }
                    }
                }
            }
            tx.commit()?;
            Ok(written)
        })
        .await
    }

    /// One automation by id (`Automation.get`).
    pub(super) async fn automation_get(&self, id: &str) -> error::Result<Option<opencode_api_types::AutomationInfo>> {
        let id = id.to_owned();
        self.run(move |db| {
            let row: Option<String> =
                db.query_row("SELECT info FROM automation WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
            row.map(|text| serde_json::from_str(&text).map_err(Into::into)).transpose()
        })
        .await
    }

    /// Automations oldest first, optionally filtered (`Automation.list`).
    pub(super) async fn automation_list(
        &self,
        session_id: Option<&str>,
        directory: Option<&str>,
    ) -> error::Result<Vec<opencode_api_types::AutomationInfo>> {
        let session_id = session_id.map(ToOwned::to_owned);
        let directory = directory.map(ToOwned::to_owned);
        self.run(move |db| {
            let mut statement = db.prepare("SELECT id, info FROM automation ORDER BY time_created ASC, id ASC")?;
            let mut rows = statement.query([])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let info: opencode_api_types::AutomationInfo = serde_json::from_str(&row.get::<_, String>(1)?)?;
                if session_id
                    .as_deref()
                    .is_some_and(|want| info.session_id.as_ref().map(|have| have.0.as_str()) != Some(want))
                {
                    continue;
                }
                if directory.as_deref().is_some_and(|want| info.directory != want) {
                    continue;
                }
                result.push(info);
            }
            Ok(result)
        })
        .await
    }

    /// Insert one automation (`Automation.create` row).
    pub(super) async fn automation_create(&self, info: &opencode_api_types::AutomationInfo) -> error::Result<()> {
        let id = info.id.0.clone();
        let text = serde_json::to_string(info)?;
        let created = info.time.created as i64;
        self.run(move |db| {
            db.execute(
                "INSERT INTO automation (id, info, time_created) VALUES (?1, ?2, ?3)",
                params![id, text, created],
            )?;
            Ok(())
        })
        .await
    }

    /// Replace one automation row (`Automation.update`/`pause`/`resume`).
    pub(super) async fn automation_replace(&self, info: &opencode_api_types::AutomationInfo) -> error::Result<bool> {
        let id = info.id.0.clone();
        let text = serde_json::to_string(info)?;
        self.run(move |db| {
            let changed = db.execute("UPDATE automation SET info = ?1 WHERE id = ?2", params![text, id])?;
            Ok(changed > 0)
        })
        .await
    }

    /// Delete one automation (`Automation.remove`).
    pub(super) async fn automation_remove(&self, id: &str) -> error::Result<bool> {
        let id = id.to_owned();
        self.run(move |db| Ok(db.execute("DELETE FROM automation WHERE id = ?1", [&id])? > 0)).await
    }

    /// Every credential (`Credential.all`): `active` marks each integration's
    /// Every credential (`Credential.all`): `active` marks each integration's
    /// selected credential (last selected wins via `currentActive`).
    pub(super) async fn credential_all(&self) -> error::Result<Vec<opencode_api_types::CredentialEntry>> {
        self.run(|db| {
            let mut statement =
                db.prepare("SELECT id, integration_id, label, value, active FROM credential ORDER BY rowid ASC")?;
            let mut rows = statement.query([])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(read_credential_entry(row)?);
            }
            Ok(result)
        })
        .await
    }

    /// One credential by id (`Credential.get`).
    pub(super) async fn credential_get(&self, id: &str) -> error::Result<Option<opencode_api_types::CredentialEntry>> {
        let id = id.to_owned();
        self.run(move |db| {
            let row: Option<opencode_api_types::CredentialEntry> = db
                .query_row(
                    "SELECT id, integration_id, label, value, active FROM credential WHERE id = ?1",
                    [&id],
                    read_credential_entry,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// Insert one credential (`Credential.create` transaction): deactivate the
    /// integration's current active when activating; pin the current legacy
    /// (unflagged) row when not activating but one exists.
    pub(super) async fn credential_create(
        &self,
        id: &str,
        integration_id: &str,
        label: &str,
        value: &serde_json::Value,
        activate: bool,
    ) -> error::Result<bool> {
        let id = id.to_owned();
        let integration_id = integration_id.to_owned();
        let label = label.to_owned();
        let value_text = serde_json::to_string(value)?;
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<(String, Option<i64>)> = tx
                .query_row(
                    "SELECT id, active FROM credential WHERE integration_id = ?1 AND (active = 1 OR active IS NULL) ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
                    [&integration_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let do_activate = activate || current.is_none();
            if do_activate {
                tx.execute(
                    "UPDATE credential SET active = 0 WHERE integration_id = ?1",
                    [&integration_id],
                )?;
            } else if let Some((current_id, active_flag)) = &current
                && active_flag.is_none()
            {
                tx.execute("UPDATE credential SET active = 1 WHERE id = ?1", [current_id])?;
            }
            let now = now_ms() as i64;
            tx.execute(
                "INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![id, integration_id, label, value_text, if do_activate { 1 } else { 0 }, now],
            )?;
            tx.commit()?;
            Ok(do_activate)
        })
        .await
    }

    /// Relabel one credential (`Credential.update`); missing ids are a no-op.
    /// Replaces a credential's stored value (TS `Credential.update` value
    /// path used after a refresh): no-op if the row is gone; returns the
    /// stored entry afterwards when present.
    pub(super) async fn credential_update_value(
        &self,
        id: &str,
        value: &serde_json::Value,
    ) -> error::Result<Option<opencode_api_types::CredentialEntry>> {
        let id = id.to_owned();
        let value_text = serde_json::to_string(value)?;
        self.run(move |db| {
            db.execute(
                "UPDATE credential SET value = ?1, time_updated = ?2 WHERE id = ?3",
                params![value_text, now_ms() as i64, id],
            )?;
            let row: Option<opencode_api_types::CredentialEntry> = db
                .query_row(
                    "SELECT id, integration_id, label, value, active FROM credential WHERE id = ?1",
                    [&id],
                    read_credential_entry,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    pub(super) async fn credential_update_label(&self, id: &str, label: &str) -> error::Result<bool> {
        let id = id.to_owned();
        let label = label.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: Option<String> =
                tx.query_row("SELECT label FROM credential WHERE id = ?1", [&id], |row| row.get(0)).optional()?;
            let Some(current_label) = current else { return Ok(false) };
            if current_label == label {
                return Ok(false);
            }
            tx.execute(
                "UPDATE credential SET label = ?1, time_updated = ?2 WHERE id = ?3",
                params![label, now_ms() as i64, id],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Activate one credential (`Credential.activate`); returns its integration
    /// when the switch happened.
    pub(super) async fn credential_activate(&self, id: &str) -> error::Result<Option<String>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let integration: Option<String> = tx
                .query_row("SELECT integration_id FROM credential WHERE id = ?1", [&id], |row| row.get(0))
                .optional()?;
            let Some(integration_id) = integration else { return Ok(None) };
            let current: Option<String> = tx
                .query_row(
                    "SELECT id FROM credential WHERE integration_id = ?1 AND (active = 1 OR active IS NULL) ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
                    [&integration_id],
                    |row| row.get(0),
                )
                .optional()?;
            if current.as_deref() == Some(id.as_str()) {
                return Ok(None);
            }
            tx.execute("UPDATE credential SET active = 0 WHERE integration_id = ?1", [&integration_id])?;
            tx.execute("UPDATE credential SET active = 1 WHERE id = ?1", [&id])?;
            tx.commit()?;
            Ok(Some(integration_id))
        })
        .await
    }

    /// Remove one credential (`Credential.remove`): when the active one goes,
    /// the newest remaining becomes active. Returns `(integration, switched_to)`.
    pub(super) async fn credential_remove(&self, id: &str) -> error::Result<Option<(String, Option<String>)>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, Option<i64>)> = tx
                .query_row(
                    "SELECT integration_id, active FROM credential WHERE id = ?1",
                    [&id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((integration_id, was_active)) = row else { return Ok(None) };
            let current: Option<String> = tx
                .query_row(
                    "SELECT id FROM credential WHERE integration_id = ?1 AND (active = 1 OR active IS NULL) ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
                    [&integration_id],
                    |row| row.get(0),
                )
                .optional()?;
            tx.execute("DELETE FROM credential WHERE id = ?1", [&id])?;
            let mut switched_to: Option<String> = None;
            if current.as_deref() == Some(id.as_str()) || was_active == Some(1) {
                let replacement: Option<String> = tx
                    .query_row(
                        "SELECT id FROM credential WHERE integration_id = ?1 ORDER BY time_created DESC, id DESC LIMIT 1",
                        [&integration_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(replacement_id) = &replacement {
                    tx.execute("UPDATE credential SET active = 1 WHERE id = ?1", [replacement_id])?;
                    switched_to = Some(replacement_id.clone());
                }
            }
            tx.commit()?;
            Ok(Some((integration_id, switched_to)))
        })
        .await
    }

    /// Whether a project row exists (`Project.get` for worktree routes).
    pub(super) async fn project_exists(&self, id: &str) -> error::Result<bool> {
        let id = id.to_owned();
        self.run(move |db| {
            Ok(db
                .query_row("SELECT EXISTS (SELECT 1 FROM project WHERE id = ?1)", [&id], |row| row.get::<_, bool>(0))?)
        })
        .await
    }

    /// Saved worktree inventory for one project, newest first (`Worktree.list`).
    pub(super) async fn worktree_list(
        &self,
        project_id: &str,
    ) -> error::Result<Vec<opencode_api_types::WorktreeDirectory>> {
        let project_id = project_id.to_owned();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT directory, strategy FROM worktree WHERE project_id = ?1 ORDER BY time_created DESC, directory ASC",
            )?;
            let mut rows = statement.query([&project_id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(opencode_api_types::WorktreeDirectory {
                    directory: row.get::<_, String>(0)?.into(),
                    strategy: row.get(1)?,
                });
            }
            Ok(result)
        })
        .await
    }

    /// Whether any stored message or inbox item references this content hash:
    /// either a `media:<hash>` URI or a blob row for the session (attachment
    /// externalization), like TS `SessionBlob.read` refs.
    pub(super) async fn hash_referenced(&self, hash: &str) -> error::Result<bool> {
        let needle = format!("media:{hash}");
        let hash_owned = hash.to_owned();
        self.run(move |db| {
            let by_message: bool = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM session_message WHERE data LIKE ?1)",
                [&format!("%{needle}%")],
                |row| row.get(0),
            )?;
            if by_message {
                return Ok(true);
            }
            let by_inbox: bool = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM session_inbox WHERE data LIKE ?1)",
                [&format!("%{needle}%")],
                |row| row.get(0),
            )?;
            if by_inbox {
                return Ok(true);
            }
            // Attachment externalization registered a blob row for this hash
            // (with a session label); that counts as referenced.
            Ok(db.query_row(
                "SELECT EXISTS (SELECT 1 FROM blob_v2 WHERE hash = ?1 AND session_id IS NOT NULL)",
                [&hash_owned],
                |row| row.get(0),
            )?)
        })
        .await
    }

    /// Blob row by content hash (`BlobStore` hash lookup for media reads).
    pub(super) async fn blob_by_hash(&self, hash: &str) -> error::Result<Option<BlobRow>> {
        let hash = hash.to_owned();
        self.run(move |db| {
            let row: Option<BlobRow> = db
                .query_row(
                    "SELECT id, session_id, hash, mime, bytes, name, width, height, duration_ms, metadata, time_created, time_updated FROM blob_v2 WHERE hash = ?1 ORDER BY time_created DESC, id DESC LIMIT 1",
                    [&hash],
                    read_blob_row,
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// Find one saved worktree row (`Worktree.ops.find`).
    pub(super) async fn worktree_find(
        &self,
        project_id: &str,
        directory: &str,
    ) -> error::Result<Option<opencode_api_types::WorktreeDirectory>> {
        let project_id = project_id.to_owned();
        let directory = directory.to_owned();
        self.run(move |db| {
            let row: Option<(String, Option<String>)> = db
                .query_row(
                    "SELECT directory, strategy FROM worktree WHERE project_id = ?1 AND directory = ?2",
                    params![project_id, directory],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(row.map(|(directory, strategy)| opencode_api_types::WorktreeDirectory {
                directory: directory.into(),
                strategy,
            }))
        })
        .await
    }

    /// Record one worktree (`Worktree.ops.create`): replace always wins;
    /// discovery only claims unowned rows or fills a missing strategy.
    pub(super) async fn worktree_record(
        &self,
        project_id: &str,
        directory: &str,
        strategy: Option<&str>,
        replace: bool,
    ) -> error::Result<bool> {
        let project_id = project_id.to_owned();
        let directory = directory.to_owned();
        let strategy = strategy.map(ToOwned::to_owned);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<Option<String>> = tx
                .query_row(
                    "SELECT strategy FROM worktree WHERE project_id = ?1 AND directory = ?2",
                    params![project_id, directory],
                    |row| row.get(0),
                )
                .optional()?;
            let now = now_ms() as i64;
            let changed = match existing {
                None => {
                    tx.execute(
                        "INSERT INTO worktree (project_id, directory, strategy, time_created) VALUES (?1, ?2, ?3, ?4)",
                        params![project_id, directory, strategy, now],
                    )?;
                    true
                }
                Some(current) => {
                    if replace {
                        if current != strategy {
                            tx.execute(
                                "UPDATE worktree SET strategy = ?1 WHERE project_id = ?2 AND directory = ?3",
                                params![strategy, project_id, directory],
                            )?;
                            true
                        } else {
                            false
                        }
                    } else if current.is_none() && strategy.is_some() {
                        tx.execute(
                            "UPDATE worktree SET strategy = ?1 WHERE project_id = ?2 AND directory = ?3",
                            params![strategy, project_id, directory],
                        )?;
                        true
                    } else {
                        false
                    }
                }
            };
            tx.commit()?;
            Ok(changed)
        })
        .await
    }

    /// Delete one saved worktree row (`Worktree.ops.remove`).
    pub(super) async fn worktree_delete(&self, project_id: &str, directory: &str) -> error::Result<bool> {
        let project_id = project_id.to_owned();
        let directory = directory.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "DELETE FROM worktree WHERE project_id = ?1 AND directory = ?2",
                params![project_id, directory],
            )? > 0;
            tx.commit()?;
            Ok(changed)
        })
        .await
    }

    /// One persisted project row by id (`Project.get`).
    pub(super) async fn project_row(&self, id: &str) -> error::Result<Option<Project>> {
        let id = id.to_owned();
        self.run(move |db| {
            type ProjectRow = (
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                i64,
                i64,
                i64,
                Option<i64>,
                String,
                Option<String>,
            );
            let row: Option<ProjectRow> = db
                .query_row(
                    "SELECT id, canonical, vcs, name, icon_url, icon_url_override, icon_color, time_created, time_updated, time_active, time_archived, sandboxes, commands FROM project WHERE id = ?1",
                    [&id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                            row.get::<_, i64>(7)?,
                            row.get::<_, i64>(8)?,
                            row.get::<_, i64>(9)?,
                            row.get(10)?,
                            row.get::<_, String>(11)?,
                            row.get(12)?,
                        ))
                    },
                )
                .optional()?;
            match row {
                Some((id, canonical, vcs, name, icon_url, icon_override, icon_color, created, updated, active, archived, sandboxes, commands)) => {
                    let icon = match (icon_url, icon_override, icon_color) {
                        (None, None, None) => None,
                        (url, override_, color) => Some(opencode_api_types::ProjectIcon { url, r#override: override_, color }),
                    };
                    Ok(Some(Project {
                        id: id.into(),
                        canonical: canonical.into(),
                        vcs: vcs.map(Into::into),
                        name,
                        icon,
                        commands: commands
                            .as_deref()
                            .and_then(|text| serde_json::from_str::<opencode_api_types::ProjectCommands>(text).ok()),
                        time: opencode_api_types::ProjectTime {
                            created,
                            updated,
                            active,
                            archived,
                        },
                        sandboxes: serde_json::from_str(&sandboxes).unwrap_or_default(),
                    }))
                }
                None => Ok(None),
            }
        })
        .await
    }

    /// Patch one project row (`Project.update`): absent fields leave the stored value, empty
    /// strings clear `name`/icon overrides and clear `commands`, `time_updated` bumps, and the
    /// updated row is returned (`None` when the project does not exist).
    pub(super) async fn project_update(
        &self,
        id: &str,
        canonical: Option<String>,
        name: Option<Option<String>>,
        icon_override: Option<Option<String>>,
        icon_color: Option<Option<String>>,
        commands: Option<Option<opencode_api_types::ProjectCommands>>,
    ) -> error::Result<Option<Project>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let exists: bool =
                tx.query_row("SELECT EXISTS (SELECT 1 FROM project WHERE id = ?1)", [&id], |row| row.get(0))?;
            if !exists {
                return Ok(None);
            }
            if let Some(canonical) = &canonical {
                tx.execute("UPDATE project SET canonical = ?1 WHERE id = ?2", params![canonical, id])?;
            }
            if let Some(name) = &name {
                tx.execute(
                    "UPDATE project SET name = ?1 WHERE id = ?2",
                    params![name.as_deref().filter(|value| !value.is_empty()), id],
                )?;
            }
            if let Some(icon_override) = &icon_override {
                tx.execute(
                    "UPDATE project SET icon_url_override = ?1 WHERE id = ?2",
                    params![icon_override.as_deref().filter(|value| !value.is_empty()), id],
                )?;
            }
            if let Some(icon_color) = &icon_color {
                tx.execute(
                    "UPDATE project SET icon_color = ?1 WHERE id = ?2",
                    params![icon_color.as_deref().filter(|value| !value.is_empty()), id],
                )?;
            }
            if let Some(commands) = &commands {
                // TS stores `{ start }` only for a non-empty start; anything else is null.
                let stored = commands
                    .as_ref()
                    .filter(|value| value.start.as_deref().is_some_and(|start| !start.is_empty()));
                tx.execute(
                    "UPDATE project SET commands = ?1 WHERE id = ?2",
                    params![stored.map(serde_json::to_string).transpose()?, id],
                )?;
            }
            tx.execute(
                "UPDATE project SET time_updated = ?1 WHERE id = ?2",
                params![now_ms() as i64, id],
            )?;
            let row = tx.query_row(
                "SELECT id, canonical, vcs, name, icon_url, icon_url_override, icon_color, time_created, time_updated, time_active, time_archived, sandboxes, commands FROM project WHERE id = ?1",
                [&id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, Option<i64>>(10)?,
                        row.get::<_, String>(11)?,
                        row.get::<_, Option<String>>(12)?,
                    ))
                },
            )?;
            let (pid, canonical, vcs, name, icon_url, icon_override, icon_color, created, updated, active, archived, sandboxes, commands) = row;
            let icon = match (icon_url, icon_override, icon_color) {
                (None, None, None) => None,
                (url, override_, color) => {
                    Some(opencode_api_types::ProjectIcon { url, r#override: override_, color })
                }
            };
            tx.commit()?;
            Ok(Some(Project {
                id: pid.into(),
                canonical: canonical.into(),
                vcs: vcs.map(Into::into),
                name,
                icon,
                commands: commands
                    .as_deref()
                    .and_then(|text| serde_json::from_str::<opencode_api_types::ProjectCommands>(text).ok()),
                time: opencode_api_types::ProjectTime { created, updated, active, archived },
                sandboxes: serde_json::from_str(&sandboxes).unwrap_or_default(),
            }))
        })
        .await
    }

    /// Insert one artifact row (`Artifact.create` local publish).
    pub(super) async fn artifact_insert(&self, row: &ArtifactRow) -> error::Result<()> {
        let row = row.clone();
        self.run(move |db| {
            db.execute(
                "INSERT INTO artifact_v2 (id, project_id, session_id, directory, provider, title, entry, url, visibility, destination, manifest, receipt, time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    row.id,
                    row.project_id,
                    row.session_id,
                    row.directory,
                    row.provider,
                    row.title,
                    row.entry,
                    row.url,
                    row.visibility,
                    row.destination,
                    row.manifest_json,
                    row.receipt_json,
                    row.time_created,
                    row.time_updated,
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// List artifacts for one project, newest update first (`Artifact.list`).
    pub(super) async fn artifact_list(
        &self,
        project_id: &str,
        session_id: Option<&str>,
        provider: Option<&str>,
    ) -> error::Result<Vec<ArtifactRow>> {
        let project_id = project_id.to_owned();
        let session_id = session_id.map(ToOwned::to_owned);
        let provider = provider.map(ToOwned::to_owned);
        self.run(move |db| {
            let mut sql = String::from(
                "SELECT id, project_id, session_id, directory, provider, title, entry, url, visibility, destination, manifest, receipt, time_created, time_updated FROM artifact_v2 WHERE project_id = ?1",
            );
            if session_id.is_some() {
                sql.push_str(" AND session_id = ?2");
            }
            if provider.is_some() {
                sql.push_str(if session_id.is_some() { " AND provider = ?3" } else { " AND provider = ?2" });
            }
            sql.push_str(" ORDER BY time_updated DESC, id DESC");
            let mut statement = db.prepare(&sql)?;
            let rows: Vec<ArtifactRow> = match (&session_id, &provider) {
                (Some(session), Some(provider)) => statement
                    .query_map(params![project_id, session, provider], read_artifact_row)?
                    .collect::<Result<_, _>>()?,
                (Some(session), None) => statement
                    .query_map(params![project_id, session], read_artifact_row)?
                    .collect::<Result<_, _>>()?,
                (None, Some(provider)) => statement
                    .query_map(params![project_id, provider], read_artifact_row)?
                    .collect::<Result<_, _>>()?,
                (None, None) => statement
                    .query_map(params![project_id], read_artifact_row)?
                    .collect::<Result<_, _>>()?,
            };
            Ok(rows)
        })
        .await
    }

    /// One artifact row in one project (`Artifact` record lookup).
    pub(super) async fn artifact_row(&self, project_id: &str, id: &str) -> error::Result<Option<ArtifactRow>> {
        let project_id = project_id.to_owned();
        let id = id.to_owned();
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT id, project_id, session_id, directory, provider, title, entry, url, visibility, destination, manifest, receipt, time_created, time_updated FROM artifact_v2 WHERE id = ?1 AND project_id = ?2",
                    params![id, project_id],
                    read_artifact_row,
                )
                .optional()?)
        })
        .await
    }

    /// The stored directory of an artifact in any project (`Artifact.locate`).
    pub(super) async fn artifact_locate(&self, id: &str) -> error::Result<Option<String>> {
        let id = id.to_owned();
        self.run(move |db| {
            Ok(db.query_row("SELECT directory FROM artifact_v2 WHERE id = ?1", [&id], |row| row.get(0)).optional()?)
        })
        .await
    }

    /// Replace one artifact's mutable fields (`Artifact.update`).
    pub(super) async fn artifact_update_row(&self, row: &ArtifactRow) -> error::Result<()> {
        let row = row.clone();
        self.run(move |db| {
            db.execute(
                "UPDATE artifact_v2 SET session_id = ?1, title = ?2, entry = ?3, url = ?4, visibility = ?5, destination = ?6, manifest = ?7, receipt = ?8, time_updated = ?9 WHERE id = ?10",
                params![
                    row.session_id,
                    row.title,
                    row.entry,
                    row.url,
                    row.visibility,
                    row.destination,
                    row.manifest_json,
                    row.receipt_json,
                    row.time_updated,
                    row.id,
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Delete one artifact row (`Artifact.remove`).
    pub(super) async fn artifact_delete(&self, id: &str) -> error::Result<()> {
        let id = id.to_owned();
        self.run(move |db| {
            db.execute("DELETE FROM artifact_v2 WHERE id = ?1", [&id])?;
            Ok(())
        })
        .await
    }

    /// Insert a machine row if absent (`Machines.add`).
    pub(super) async fn machine_insert(&self, id: &str) -> error::Result<()> {
        let id = id.to_owned();
        self.run(move |db| {
            db.execute("INSERT OR IGNORE INTO machine_v2 (id) VALUES (?1)", [&id])?;
            Ok(())
        })
        .await
    }

    /// All machine rows in insertion order (`Machines` list).
    pub(super) async fn machine_list(&self) -> error::Result<Vec<MachineRow>> {
        self.run(|db| {
            let mut statement = db.prepare(
                "SELECT id, key, invite_hash, invite_expires, invite_replace FROM machine_v2 ORDER BY rowid ASC",
            )?;
            let rows = statement.query_map([], read_machine_row)?.collect::<Result<_, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// One machine row by id.
    pub(super) async fn machine_row(&self, id: &str) -> error::Result<Option<MachineRow>> {
        let id = id.to_owned();
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT id, key, invite_hash, invite_expires, invite_replace FROM machine_v2 WHERE id = ?1",
                    [&id],
                    read_machine_row,
                )
                .optional()?)
        })
        .await
    }

    /// Store the pending invitation for one machine (`Machines.invite`).
    pub(super) async fn machine_set_invite(
        &self,
        id: &str,
        hash: &str,
        expires: i64,
        replace: bool,
    ) -> error::Result<()> {
        let id = id.to_owned();
        let hash = hash.to_owned();
        self.run(move |db| {
            db.execute(
                "UPDATE machine_v2 SET invite_hash = ?1, invite_expires = ?2, invite_replace = ?3 WHERE id = ?4",
                params![hash, expires, replace as i64, id],
            )?;
            Ok(())
        })
        .await
    }

    /// Clear the pending invitation (`Machines.join` spent / remove).
    pub(super) async fn machine_clear_invite(&self, id: &str) -> error::Result<()> {
        let id = id.to_owned();
        self.run(move |db| {
            db.execute(
                "UPDATE machine_v2 SET invite_hash = NULL, invite_expires = NULL, invite_replace = 0 WHERE id = ?1",
                [&id],
            )?;
            Ok(())
        })
        .await
    }

    /// Pair a worker key with its machine (`Machines.join`): spends the invite
    /// either way once matched, refuses reuse of a key paired elsewhere.
    /// Returns the machine id on success.
    pub(super) async fn machine_join(
        &self,
        secret_hash: &str,
        key_b64: &str,
        now: i64,
    ) -> error::Result<Option<String>> {
        let secret_hash = secret_hash.to_owned();
        let key_b64 = key_b64.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let found: Option<(String, Option<i64>, i64, Option<String>)> = tx
                .query_row(
                    "SELECT id, invite_expires, invite_replace, key FROM machine_v2 WHERE invite_hash = ?1",
                    [&secret_hash],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((id, expires, replace, existing_key)) = found else { return Ok(None) };
            // Spent on the try, not on success.
            tx.execute(
                "UPDATE machine_v2 SET invite_hash = NULL, invite_expires = NULL, invite_replace = 0 WHERE id = ?1",
                [&id],
            )?;
            if expires.is_none_or(|value| now >= value) {
                tx.commit()?;
                return Ok(None);
            }
            if existing_key.is_some() && replace == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let taken: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM machine_v2 WHERE key = ?1 AND id != ?2)",
                params![key_b64, id],
                |row| row.get(0),
            )?;
            if taken {
                tx.commit()?;
                return Ok(None);
            }
            tx.execute("UPDATE machine_v2 SET key = ?1 WHERE id = ?2", params![key_b64, id])?;
            tx.commit()?;
            Ok(Some(id))
        })
        .await
    }

    /// The machine a paired worker key belongs to (`Machines.identify`).
    pub(super) async fn machine_identify(&self, key_b64: &str) -> error::Result<Option<String>> {
        let key_b64 = key_b64.to_owned();
        self.run(move |db| {
            Ok(db.query_row("SELECT id FROM machine_v2 WHERE key = ?1", [&key_b64], |row| row.get(0)).optional()?)
        })
        .await
    }

    /// Delete a machine row (`Machines.remove`); false when absent.
    pub(super) async fn machine_delete(&self, id: &str) -> error::Result<bool> {
        let id = id.to_owned();
        self.run(move |db| {
            let deleted = db.execute("DELETE FROM machine_v2 WHERE id = ?1", [&id])? > 0;
            Ok(deleted)
        })
        .await
    }

    /// Stage a revert boundary (`SessionRevert.stage` without snapshots):
    /// the message must exist in this session; the stored revert keeps the
    /// previous snapshot id and an empty file list (no snapshots captured).
    pub(super) async fn revert_stage(
        &self,
        session_id: &str,
        message_id: &str,
        snapshot: Option<String>,
        diff_files: Vec<opencode_api_types::FileDiffInfo>,
    ) -> error::Result<Option<RevertStage>> {
        let session_id = session_id.to_owned();
        let message_id = message_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let exists: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM session_message WHERE session_id = ?1 AND id = ?2)",
                params![session_id, message_id],
                |row| row.get(0),
            )?;
            if !exists {
                return Ok(Some(RevertStage::MissingMessage));
            }
            let snapshot = session
                .revert
                .as_ref()
                .and_then(|revert| revert.snapshot.clone())
                .or_else(|| snapshot.map(|id| id.into()));
            let previous_files = session.revert.as_ref().and_then(|revert| revert.files.clone());
            let has_snapshot = snapshot.is_some();
            let revert = opencode_api_types::SessionRevert {
                message_id: message_id.clone().into(),
                part_id: None,
                snapshot,
                files: Some(if has_snapshot { diff_files } else { previous_files.unwrap_or_default() }),
            };
            session.revert = Some(revert.clone());
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(RevertStage::Staged(revert)))
        })
        .await
    }

    /// Revert plan (`SessionRevert.plan`): changed files after `message_id`
    /// mapped to the first assistant step's start tree that touched them.
    pub(super) async fn revert_plan(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> error::Result<Option<Vec<(String, String)>>> {
        let session_id = session_id.to_owned();
        let message_id = message_id.to_owned();
        self.run(move |db| {
            let boundary: Option<i64> = db
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, message_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(boundary) = boundary else { return Ok(None) };
            let rows: Vec<(Option<String>, Option<String>)> = {
                let mut statement = db.prepare(
                    "SELECT json_extract(data, '$.snapshot.start'), json_extract(data, '$.snapshot.files') FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'assistant' AND seq > ?2 ORDER BY seq ASC",
                )?;
                let mut rows = statement.query(params![session_id, boundary])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    out.push((row.get(0)?, row.get(1)?));
                }
                out
            };
            let mut files: Vec<(String, String)> = Vec::new();
            for (start, files_json) in rows {
                let (Some(start), Some(files_json)) = (start, files_json) else { continue };
                let list: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
                for file in list {
                    if !files.iter().any(|(have, _)| *have == file) {
                        files.push((file, start.clone()));
                    }
                }
            }
            Ok(Some(files))
        })
        .await
    }

    /// Clear a staged revert (`SessionRevert.clear`): returns whether one was staged.
    pub(super) async fn revert_clear(&self, session_id: &str) -> error::Result<Option<bool>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let had = session.revert.take().is_some();
            if had {
                session.time.updated = now_ms() as f64;
                tx.execute(
                    "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&session)?, session.id.0],
                )?;
                tx.commit()?;
            }
            Ok(Some(had))
        })
        .await
    }

    /// Commit a staged revert (`SessionRevert.commit` projection): delete
    /// messages and inbox items at/after the boundary seq, clear `revert`.
    /// Returns the boundary message id when one was staged.
    pub(super) async fn revert_commit(&self, session_id: &str) -> error::Result<Option<Option<String>>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let Some(revert) = session.revert.take() else { return Ok(Some(None)) };
            let boundary: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![session_id, revert.message_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(seq) = boundary else {
                // Boundary already gone: still clear the staged revert.
                session.time.updated = now_ms() as f64;
                tx.execute(
                    "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&session)?, session.id.0],
                )?;
                tx.commit()?;
                return Ok(Some(Some(revert.message_id.0)));
            };
            tx.execute("DELETE FROM session_message WHERE session_id = ?1 AND seq >= ?2", params![session_id, seq])?;
            tx.execute("DELETE FROM session_inbox WHERE session_id = ?1 AND seq >= ?2", params![session_id, seq])?;
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(Some(revert.message_id.0)))
        })
        .await
    }

    /// Context-usage inputs (`SessionContextUsage.loadAndPrepare` subset):
    /// session model, max seq, completed-compaction count, active-epoch
    /// messages (from the latest completed compaction), and the last
    /// assistant step's model/usage.
    pub(super) async fn context_usage_data(&self, session_id: &str) -> error::Result<Option<ContextUsageData>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let Some(session) = read_session(db, &session_id)? else { return Ok(None) };
            let through_seq: Option<i64> = db
                .query_row(
                    "SELECT max(seq) FROM session_message WHERE session_id = ?1",
                    [&session_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let compaction_count: i64 = db.query_row(
                "SELECT count(*) FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'compaction' AND json_extract(data, '$.status') = 'completed'",
                [&session_id],
                |row| row.get(0),
            )?;
            let last_model: Option<String> = db
                .query_row(
                    "SELECT json_extract(data, '$.model') FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'assistant' ORDER BY seq DESC LIMIT 1",
                    [&session_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            let last_usage: Option<(i64, i64, i64, i64, i64)> = db
                .query_row(
                    "SELECT coalesce(json_extract(data, '$.tokens.input'), 0), coalesce(json_extract(data, '$.tokens.output'), 0), coalesce(json_extract(data, '$.tokens.reasoning'), 0), coalesce(json_extract(data, '$.tokens.cache.read'), 0), coalesce(json_extract(data, '$.tokens.cache.write'), 0) FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'assistant' ORDER BY seq DESC LIMIT 1",
                    [&session_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )
                .optional()?;
            let messages = {
                let boundary: Option<i64> = db
                    .query_row(
                        "SELECT seq FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'compaction' AND json_extract(data, '$.status') = 'completed' ORDER BY seq DESC LIMIT 1",
                        [&session_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let sql = match boundary {
                    Some(seq) => format!(
                        "SELECT seq, data FROM session_message WHERE session_id = '{session_id}' AND seq >= {seq} ORDER BY seq ASC"
                    ),
                    None => format!("SELECT seq, data FROM session_message WHERE session_id = '{session_id}' ORDER BY seq ASC"),
                };
                let mut statement = db.prepare(&sql)?;
                let mut rows = statement.query([])?;
                let mut out = Vec::new();
                while let Some(row) = rows.next()? {
                    let seq: i64 = row.get(0)?;
                    let data: String = row.get(1)?;
                    if let Ok(message) = serde_json::from_str::<opencode_api_types::SessionMessageInfo>(&data) {
                        out.push((seq, message));
                    }
                }
                out
            };
            Ok(Some(ContextUsageData {
                messages,
                session_model: session.model.clone(),
                last_model: last_model.and_then(|text| serde_json::from_str::<opencode_api_types::ModelRef>(&text).ok()),
                through_seq: through_seq.unwrap_or(0),
                compaction_count,
                last_usage,
            }))
        })
        .await
    }

    pub(super) async fn create(&self, mut session: SessionInfo) -> error::Result<SessionInfo> {
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if let Some(existing) = read_session(&tx, &session.id.0)? {
                return Ok(existing);
            }
            session.time.created = now_ms() as f64;
            session.time.updated = session.time.created;
            tx.execute(
                "INSERT INTO session_v2 (id, info) VALUES (?1, ?2)",
                params![session.id.0, serde_json::to_string(&session)?],
            )?;
            tx.commit()?;
            Ok(session)
        })
        .await
    }

    pub(super) async fn admit(&self, mut item: SessionInboxUser) -> error::Result<Result<SessionInboxUser, Rejection>> {
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &item.session_id.0)? else { return Ok(Err(Rejection::Missing)) };
            let pending: Option<String> = tx
                .query_row("SELECT data FROM session_inbox WHERE id = ?1", [&item.id.0], |row| row.get(0))
                .optional()?;
            if let Some(pending) = pending {
                let pending: SessionInboxUser = serde_json::from_str(&pending)?;
                return Ok(if pending.session_id == item.session_id { Ok(pending) } else { Err(Rejection::Conflict) });
            }
            let delivered: bool =
                tx.query_row("SELECT EXISTS (SELECT 1 FROM session_message WHERE id = ?1)", [&item.id.0], |row| {
                    row.get(0)
                })?;
            if delivered {
                return Ok(Err(Rejection::Conflict));
            }
            item.time.created = now_ms() as f64;
            tx.execute(
                "INSERT INTO session_inbox (id, session_id, data) VALUES (?1, ?2, ?3)",
                params![item.id.0, item.session_id.0, serde_json::to_string(&item)?],
            )?;
            session.time.updated = item.time.created;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Ok(item))
        })
        .await
    }

    /// Admit one synthetic inbox item (`SessionSynthetic`): first admission wins for the
    /// same session (retries return the stored item); another session or an already
    /// delivered id is `Conflict`.
    pub(super) async fn admit_synthetic(
        &self,
        mut item: SessionInboxSynthetic,
    ) -> error::Result<Result<SessionInboxSynthetic, Rejection>> {
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &item.session_id.0)? else { return Ok(Err(Rejection::Missing)) };
            let pending: Option<String> = tx
                .query_row("SELECT data FROM session_inbox WHERE id = ?1", [&item.id.0], |row| row.get(0))
                .optional()?;
            if let Some(pending) = pending {
                let pending: SessionInboxSynthetic = serde_json::from_str(&pending)?;
                return Ok(if pending.session_id == item.session_id { Ok(pending) } else { Err(Rejection::Conflict) });
            }
            let delivered_row: Option<String> = tx
                .query_row("SELECT data FROM session_message WHERE id = ?1", [&item.id.0], |row| row.get(0))
                .optional()?;
            if let Some(data) = delivered_row {
                // `promotedFromMessage`: an already-delivered synthetic in this session
                // reconciles to its stored payload with the requested delivery.
                let message: SessionMessageInfo = serde_json::from_str(&data)?;
                return match message {
                    SessionMessageInfo::Synthetic(synthetic) if synthetic.id == item.id => {
                        Ok(Ok(SessionInboxSynthetic {
                            id: synthetic.id.clone(),
                            session_id: item.session_id.clone(),
                            time: synthetic.time.clone(),
                            r#type: Default::default(),
                            payload: opencode_api_types::SessionInboxSyntheticPayload {
                                text: synthetic.text.clone(),
                                description: synthetic.description.clone(),
                                metadata: synthetic.metadata.clone(),
                            },
                            delivery: item.delivery.clone(),
                        }))
                    }
                    _ => Ok(Err(Rejection::Conflict)),
                };
            }
            item.time.created = now_ms() as f64;
            tx.execute(
                "INSERT INTO session_inbox (id, session_id, data) VALUES (?1, ?2, ?3)",
                params![item.id.0, item.session_id.0, serde_json::to_string(&item)?],
            )?;
            session.time.updated = item.time.created;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Ok(item))
        })
        .await
    }

    /// Admit a compaction request (`SessionInbox.admitCompaction`): an existing
    /// pending compaction for the session (or the exact id) is returned as-is;
    /// a delivered id or another session's id is `Conflict`; a missing session
    /// is `Missing`.
    pub(super) async fn admit_compaction(
        &self,
        item_id: &str,
        session_id: &str,
        delivery: SessionInboxDelivery,
    ) -> error::Result<Result<opencode_api_types::SessionInboxCompaction, Rejection>> {
        let item_id = item_id.to_owned();
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(Err(Rejection::Missing)) };
            let exact: Option<String> = tx
                .query_row("SELECT data FROM session_inbox WHERE id = ?1", [&item_id], |row| row.get(0))
                .optional()?;
            if let Some(data) = exact {
                let value: serde_json::Value = serde_json::from_str(&data)?;
                if value.get("type").and_then(serde_json::Value::as_str) == Some("compaction")
                    && value.get("sessionID").and_then(serde_json::Value::as_str) == Some(session_id.as_str())
                {
                    let item: opencode_api_types::SessionInboxCompaction = serde_json::from_value(value)?;
                    return Ok(Ok(item));
                }
                return Ok(Err(Rejection::Conflict));
            }
            let delivered: bool =
                tx.query_row("SELECT EXISTS (SELECT 1 FROM session_message WHERE id = ?1)", [&item_id], |row| {
                    row.get(0)
                })?;
            if delivered {
                return Ok(Err(Rejection::Conflict));
            }
            let pending: Option<String> = tx
                .query_row(
                    "SELECT data FROM session_inbox WHERE session_id = ?1 AND json_extract(data, '$.type') = 'compaction' ORDER BY seq ASC LIMIT 1",
                    [&session_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(data) = pending {
                let item: opencode_api_types::SessionInboxCompaction = serde_json::from_str(&data)?;
                return Ok(Ok(item));
            }
            let item = opencode_api_types::SessionInboxCompaction {
                id: item_id.clone().into(),
                session_id: session_id.clone().into(),
                time: Default::default(),
                r#type: Default::default(),
                payload: opencode_api_types::de::NotNull(serde_json::json!({})),
                delivery,
            };
            let mut stored = serde_json::to_value(&item)?;
            if let Some(object) = stored.as_object_mut() {
                let now = now_ms() as f64;
                object.insert("time".into(), serde_json::json!({ "created": now }));
            }
            tx.execute(
                "INSERT INTO session_inbox (id, session_id, data) VALUES (?1, ?2, ?3)",
                params![item_id, session_id, serde_json::to_string(&stored)?],
            )?;
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            let admitted: opencode_api_types::SessionInboxCompaction = serde_json::from_value(stored)?;
            Ok(Ok(admitted))
        })
        .await
    }

    /// Cancel one pending inbox item (`SessionInbox.cancel`): missing session is
    /// `Missing`; a missing or already-delivered item is `Conflict` (the HTTP cancel
    /// handler swallows conflicts as a no-op, like TS).
    pub(super) async fn cancel_inbox(&self, session_id: &str, inbox_id: &str) -> error::Result<Result<(), Rejection>> {
        let session_id = session_id.to_owned();
        let inbox_id = inbox_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_none() {
                tx.rollback()?;
                return Ok(Err(Rejection::Missing));
            }
            let pending: Option<String> = tx
                .query_row(
                    "SELECT data FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![inbox_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;
            if pending.is_none() {
                tx.rollback()?;
                return Ok(Err(Rejection::Conflict));
            }
            tx.execute("DELETE FROM session_inbox WHERE id = ?1 AND session_id = ?2", params![inbox_id, session_id])?;
            tx.commit()?;
            Ok(Ok(()))
        })
        .await
    }

    /// Change a pending item's delivery (`SessionInbox.steer`/`queue`): missing session
    /// is `Missing`; a missing or already-delivered item is `Conflict`.
    pub(super) async fn set_inbox_delivery(
        &self,
        session_id: &str,
        inbox_id: &str,
        delivery: SessionInboxDelivery,
    ) -> error::Result<Result<(), Rejection>> {
        let session_id = session_id.to_owned();
        let inbox_id = inbox_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if read_session(&tx, &session_id)?.is_none() {
                tx.rollback()?;
                return Ok(Err(Rejection::Missing));
            }
            let pending: Option<String> = tx
                .query_row(
                    "SELECT data FROM session_inbox WHERE id = ?1 AND session_id = ?2",
                    params![inbox_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(pending) = pending else {
                tx.rollback()?;
                return Ok(Err(Rejection::Conflict));
            };
            let mut item: serde_json::Value = serde_json::from_str(&pending)?;
            item["delivery"] = serde_json::to_value(&delivery)?;
            tx.execute(
                "UPDATE session_inbox SET data = ?1 WHERE id = ?2 AND session_id = ?3",
                params![serde_json::to_string(&item)?, inbox_id, session_id],
            )?;
            tx.commit()?;
            Ok(Ok(()))
        })
        .await
    }

    /// Deliver the next promotable inbox batch in one transaction: steered items always promote;
    /// queued items promote only at an idle boundary (a fresh drain). Delivery consumes the inbox
    /// rows and inserts the visible messages (user or synthetic), oldest first, in the same
    /// transaction — the durable equivalent of `SessionInbox` delivery in TypeScript. Returns the
    /// delivered inbox ids (empty when nothing is promotable) or `None` when the session does
    /// not exist.
    pub(super) async fn deliver(
        &self,
        id: &str,
        promotable: super::coordinator::Promotable,
    ) -> error::Result<Option<Vec<String>>> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(session) = read_session(&tx, &id)? else { return Ok(None) };
            let mut statement = tx.prepare("SELECT data FROM session_inbox WHERE session_id = ?1 ORDER BY seq ASC")?;
            let mut rows = statement.query([&id])?;
            let mut pending: Vec<serde_json::Value> = Vec::new();
            while let Some(row) = rows.next()? {
                pending.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
            drop(rows);
            drop(statement);
            let mut delivered: Vec<String> = Vec::new();
            let mut batch: Vec<serde_json::Value> = Vec::new();
            for item in pending {
                let delivery = item.get("delivery").and_then(|d| d.as_str()).unwrap_or("");
                match delivery {
                    "steer" => batch.push(item),
                    "queue" => {
                        if matches!(promotable, super::coordinator::Promotable::Input) && batch.is_empty() {
                            batch.push(item);
                            break;
                        }
                        break;
                    }
                    _ => break,
                }
            }
            for item in batch {
                let item_id = item.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let message: SessionMessageInfo = match item.get("type").and_then(serde_json::Value::as_str) {
                    Some("compaction") => {
                        let compaction: SessionInboxCompaction = serde_json::from_value(item.clone())?;
                        SessionMessageInfo::Compaction(SessionMessageCompaction::Running(
                            SessionMessageCompactionRunning {
                                r#type: Default::default(),
                                id: compaction.id.clone(),
                                metadata: None,
                                time: compaction.time.clone(),
                                status: Default::default(),
                                reason: SessionMessageCompactionRunningReason::Manual,
                                summary: String::new(),
                            },
                        ))
                    }
                    Some("synthetic") => {
                        let synthetic: SessionInboxSynthetic = serde_json::from_value(item.clone())?;
                        SessionMessageInfo::Synthetic(SessionMessageSynthetic {
                            id: synthetic.id.clone(),
                            metadata: synthetic.payload.metadata.clone(),
                            time: synthetic.time.clone(),
                            text: synthetic.payload.text.clone(),
                            description: synthetic.payload.description.clone(),
                            r#type: Default::default(),
                        })
                    }
                    _ => {
                        let user: SessionInboxUser = serde_json::from_value(item.clone())?;
                        SessionMessageInfo::User(SessionMessageUser {
                            id: user.id.clone(),
                            metadata: user.payload.metadata.clone(),
                            time: user.time.clone(),
                            text: user.payload.text.clone(),
                            files: user.payload.files.clone(),
                            agents: user.payload.agents.clone(),
                            skills: user.payload.skills.clone(),
                            r#type: Default::default(),
                        })
                    }
                };
                let session_key = session.id.0.clone();
                tx.execute(
                    "INSERT INTO session_message (id, session_id, data) VALUES (?1, ?2, ?3)",
                    params![item_id, session_key, serde_json::to_string(&message)?],
                )?;
                tx.execute("DELETE FROM session_inbox WHERE id = ?1", [&item_id])?;
                delivered.push(item_id);
            }
            if !delivered.is_empty() {
                let mut updated = session;
                updated.time.updated = now_ms() as f64;
                tx.execute(
                    "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&updated)?, updated.id.0],
                )?;
            }
            tx.commit()?;
            Ok(Some(delivered))
        })
        .await
    }

    /// Apply a move directly (idle case): rewrite the session's location/project/subpath
    /// and cancel every pending inbox item (`SessionInbox.moveIDs`), returning the
    /// cancelled ids in admission order. `None` when the session does not exist.
    pub(super) async fn apply_move(
        &self,
        session_id: &str,
        location: opencode_api_types::LocationPublicRef,
        project_id: opencode_api_types::ProjectID,
        subpath: Option<opencode_api_types::RelativePath>,
    ) -> error::Result<Option<Vec<String>>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let mut statement = tx.prepare("SELECT id FROM session_inbox WHERE session_id = ?1 ORDER BY seq ASC")?;
            let mut rows = statement.query([&session_id])?;
            let mut cancelled = Vec::new();
            while let Some(row) = rows.next()? {
                cancelled.push(row.get::<_, String>(0)?);
            }
            drop(rows);
            drop(statement);
            for id in &cancelled {
                tx.execute("DELETE FROM session_inbox WHERE id = ?1", [id])?;
            }
            session.location = location;
            session.project_id = project_id;
            session.subpath = subpath;
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(cancelled))
        })
        .await
    }

    /// Admit a pending `move` item (active case). The row mirrors TS
    /// `SessionInbox.Item` with `type: "move"` and a `MovePayload` (location /
    /// projectID / subpath); delivery converts it.
    pub(super) async fn admit_move(
        &self,
        session_id: &str,
        item_id: &str,
        destination: serde_json::Value,
        delivery: SessionInboxDelivery,
    ) -> error::Result<bool> {
        let session_id = session_id.to_owned();
        let item_id = item_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(false) };
            let mut item = serde_json::Map::new();
            item.insert("id".into(), serde_json::Value::String(item_id.clone()));
            item.insert("sessionID".into(), serde_json::Value::String(session_id.clone()));
            item.insert("time".into(), serde_json::json!({ "created": now_ms() }));
            item.insert("type".into(), serde_json::Value::String("move".into()));
            item.insert("payload".into(), destination);
            item.insert("delivery".into(), serde_json::to_value(delivery)?);
            tx.execute(
                "INSERT INTO session_inbox (id, session_id, data) VALUES (?1, ?2, ?3)",
                params![item_id, session_id, serde_json::Value::Object(item).to_string()],
            )?;
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Direct children of a session in the same directory (`store.list({directory,
    /// parentID})` in TS move propagation).
    pub(super) async fn move_children(&self, parent_id: &str, directory: &str) -> error::Result<Vec<String>> {
        let parent_id = parent_id.to_owned();
        let directory = directory.to_owned();
        self.run(move |db| {
            let mut statement = db.prepare(
                "SELECT id FROM session_v2 WHERE json_extract(info, '$.parentID') = ?1 AND json_extract(info, '$.location.directory') = ?2 ORDER BY id ASC",
            )?;
            let mut rows = statement.query(params![parent_id, directory])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(row.get::<_, String>(0)?);
            }
            Ok(result)
        })
        .await
    }

    /// Append one visible message (assistant reply or idle marker) and advance the session's
    /// updated time in the same transaction.
    pub(super) async fn append_message(
        &self,
        session_id: &str,
        message: SessionMessageInfo,
    ) -> error::Result<Option<()>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            tx.execute(
                "INSERT INTO session_message (id, session_id, data) VALUES (?1, ?2, ?3)",
                params![message.id(), session_id, serde_json::to_string(&message)?],
            )?;
            session.time.updated = now_ms() as f64;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(()))
        })
        .await
    }

    /// Record the busy period's outcome on the session row: idle time, outcome, and accumulated
    /// cost/tokens from the assistant step. Never touches the coordinator's active set.
    pub(super) async fn settle_outcome(
        &self,
        session_id: &str,
        outcome: SessionInfoOutcome,
        cost: f64,
        tokens: opencode_api_types::TokenUsageInfo,
    ) -> error::Result<Option<()>> {
        let session_id = session_id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut session) = read_session(&tx, &session_id)? else { return Ok(None) };
            let now = now_ms() as f64;
            session.time.idle = Some(now);
            session.time.updated = now;
            session.outcome = Some(outcome);
            session.cost += cost;
            session.tokens.input += tokens.input;
            session.tokens.output += tokens.output;
            session.tokens.reasoning += tokens.reasoning;
            session.tokens.cache.read += tokens.cache.read;
            session.tokens.cache.write += tokens.cache.write;
            tx.execute(
                "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                params![serde_json::to_string(&session)?, session.id.0],
            )?;
            tx.commit()?;
            Ok(Some(()))
        })
        .await
    }

    /// Upsert one resolved project the way TS `persist` does: insert on first sight, and on
    /// conflict only replace the canonical directory when the stored one is gone, otherwise
    /// keep the stored row (including its timestamps and archived state).
    pub(super) async fn upsert_project(&self, project: &Project) -> error::Result<()> {
        let project = project.clone();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing: Option<(String, Option<String>)> = tx
                .query_row("SELECT canonical, vcs FROM project WHERE id = ?1", [&project.id.0], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            let now = now_ms() as i64;
            match existing {
                None => {
                    tx.execute(
                        "INSERT INTO project (id, canonical, vcs, name, icon_url, icon_url_override, icon_color, time_created, time_updated, time_active, time_archived, sandboxes, commands) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                        params![
                            project.id.0,
                            project.canonical.0,
                            project.vcs.as_ref().map(|vcs| vcs.0.clone()),
                            project.name,
                            project.icon.as_ref().and_then(|icon| icon.url.clone()),
                            project.icon.as_ref().and_then(|icon| icon.r#override.clone()),
                            project.icon.as_ref().and_then(|icon| icon.color.clone()),
                            project.time.created,
                            project.time.updated,
                            project.time.active,
                            project.time.archived,
                            serde_json::to_string(&project.sandboxes)?,
                            project.commands.as_ref().map(serde_json::to_string).transpose()?,
                        ],
                    )?;
                }
                Some((stored_canonical, stored_vcs)) => {
                    let vcs = project.vcs.as_ref().map(|value| value.0.clone());
                    let next_vcs = match (&stored_vcs, &vcs) {
                        (Some(old), Some(new)) if old != new => Some(new.clone()),
                        (None, Some(new)) => Some(new.clone()),
                        (old, _) => old.clone(),
                    };
                    let replace_canonical = stored_canonical != project.canonical.0
                        && !Path::new(&stored_canonical).exists();
                    tx.execute(
                        "UPDATE project SET canonical = ?1, vcs = ?2 WHERE id = ?3",
                        params![
                            if replace_canonical { project.canonical.0.clone() } else { stored_canonical },
                            next_vcs,
                            project.id.0,
                        ],
                    )?;
                    let _ = now;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Record project activity the way TS `activate` throttles it: at most once per minute per
    /// project. The throttling map is process-local, like the original. Wired to location
    /// lifecycle once event-driven activation lands; kept beside the row it updates.
    #[allow(dead_code)]
    pub(super) async fn activate_project(&self, id: &str) -> error::Result<()> {
        let id = id.to_owned();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE project SET time_active = ?1 WHERE id = ?2 AND time_archived IS NULL",
                params![now_ms() as i64, id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// List known projects in TS order (`time_active` desc, `id` asc), excluding archived ones
    /// unless `archived` is set — mirroring `Project.list`.
    /// The model of the most recently updated unarchived top-level session, like the
    /// TS `Model.default` fallback. Returns `(providerID, modelID)` when set.
    pub(super) async fn recent_session_model(&self) -> error::Result<Option<(String, String)>> {
        self.run(|db| {
            let mut statement = db.prepare("SELECT info FROM session_v2")?;
            let mut rows = statement.query([])?;
            let mut best: Option<(i64, String, String)> = None;
            while let Some(row) = rows.next()? {
                let info: String = row.get(0)?;
                let value: serde_json::Value = serde_json::from_str(&info)?;
                if value.get("parentID").is_some_and(|parent| !parent.is_null()) {
                    continue;
                }
                if value.get("time").and_then(|time| time.get("archived")).is_some() {
                    continue;
                }
                let Some(model) = value.get("model") else { continue };
                let (Some(provider), Some(id)) = (
                    model.get("providerID").and_then(serde_json::Value::as_str),
                    model.get("id").and_then(serde_json::Value::as_str),
                ) else {
                    continue;
                };
                let updated = value
                    .get("time")
                    .and_then(|time| time.get("updated"))
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                let candidate = (updated, provider.to_owned(), id.to_owned());
                if best.as_ref().is_none_or(|(current, _, _)| candidate.0 > *current) {
                    best = Some(candidate);
                }
            }
            Ok(best.map(|(_, provider, id)| (provider, id)))
        })
        .await
    }

    pub(super) async fn list_projects(&self, archived: bool) -> error::Result<Vec<Project>> {
        self.run(move |db| {
            let sql = if archived {
                "SELECT id, canonical, vcs, name, icon_url, icon_url_override, icon_color, time_created, time_updated, time_active, time_archived, sandboxes, commands FROM project ORDER BY time_active DESC, id ASC"
            } else {
                "SELECT id, canonical, vcs, name, icon_url, icon_url_override, icon_color, time_created, time_updated, time_active, time_archived, sandboxes, commands FROM project WHERE time_archived IS NULL ORDER BY time_active DESC, id ASC"
            };
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query([])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                let icon_url: Option<String> = row.get(4)?;
                let icon_override: Option<String> = row.get(5)?;
                let icon_color: Option<String> = row.get(6)?;
                let sandboxes: String = row.get(11)?;
                let commands: Option<String> = row.get(12)?;
                result.push(Project {
                    id: row.get::<_, String>(0)?.into(),
                    canonical: row.get::<_, String>(1)?.into(),
                    vcs: row.get::<_, Option<String>>(2)?.map(Into::into),
                    name: row.get(3)?,
                    icon: (icon_url.is_some() || icon_override.is_some() || icon_color.is_some()).then_some(
                        opencode_api_types::ProjectIcon { url: icon_url, r#override: icon_override, color: icon_color },
                    ),
                    commands: commands
                        .as_deref()
                        .and_then(|text| serde_json::from_str(text).ok()),
                    time: opencode_api_types::ProjectTime {
                        created: row.get(7)?,
                        updated: row.get(8)?,
                        active: row.get(9)?,
                        archived: row.get(10)?,
                    },
                    sandboxes: serde_json::from_str(&sandboxes).unwrap_or_default(),
                });
            }
            Ok(result)
        })
        .await
    }

    pub(super) async fn inbox(&self, id: &str) -> error::Result<Option<Vec<SessionInboxUser>>> {
        self.list(id, "SELECT data FROM session_inbox WHERE session_id = ?1 ORDER BY seq ASC").await
    }

    /// Replace a running compaction message with its completed checkpoint
    /// (TS message-updater publish on summary success).
    pub(super) async fn replace_compaction_completed(
        &self,
        session_id: &str,
        message_id: &str,
        reason: SessionMessageCompactionRunningReason,
        summary: &str,
        model: &ModelRef,
        tokens: Option<opencode_api_types::TokenUsageInfo>,
        keep_id: Option<&str>,
    ) -> error::Result<()> {
        self.replace_compaction_completed_native(session_id, message_id, reason, summary, model, tokens, keep_id, None)
            .await
    }

    /// Like [`replace_compaction_completed`](Self::replace_compaction_completed)
    /// but carries a provider-native replacement window (`native.messages`)
    /// instead of the textual kept range.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn replace_compaction_completed_native(
        &self,
        session_id: &str,
        message_id: &str,
        reason: SessionMessageCompactionRunningReason,
        summary: &str,
        model: &ModelRef,
        tokens: Option<opencode_api_types::TokenUsageInfo>,
        keep_id: Option<&str>,
        native: Option<opencode_api_types::SessionMessageNative>,
    ) -> error::Result<()> {
        let session_id = session_id.to_owned();
        let message_id = message_id.to_owned();
        let summary = summary.to_owned();
        let model = model.clone();
        let keep_id = keep_id.map(ToOwned::to_owned);
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut existing) = read_message(&tx, &message_id, &session_id)? else {
                return Ok(());
            };
            let time = match &existing {
                SessionMessageInfo::Compaction(SessionMessageCompaction::Running(r)) => r.time.clone(),
                _ => return Ok(()),
            };
            let metadata = keep_id
                .map(|keep_id| indexmap::IndexMap::from([("keepID".to_owned(), serde_json::Value::String(keep_id))]));
            let completed = SessionMessageInfo::Compaction(SessionMessageCompaction::Completed(
                SessionMessageCompactionCompleted {
                    r#type: Default::default(),
                    id: message_id.clone().into(),
                    metadata,
                    time,
                    status: Default::default(),
                    reason,
                    model: Some(model),
                    credential_id: None,
                    native,
                    summary,
                    cost: None,
                    tokens,
                },
            ));
            tx.execute(
                "UPDATE session_message SET data = ?1 WHERE id = ?2 AND session_id = ?3",
                params![serde_json::to_string(&completed)?, message_id, session_id],
            )?;
            if let Some(session) = read_session(&tx, &session_id)? {
                let mut updated = session;
                updated.time.updated = now_ms() as f64;
                tx.execute(
                    "UPDATE session_v2 SET info = ?1 WHERE id = ?2",
                    params![serde_json::to_string(&updated)?, updated.id.0],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Replace a running compaction message with its failed checkpoint.
    pub(super) async fn replace_compaction_failed(
        &self,
        session_id: &str,
        message_id: &str,
        reason: SessionMessageCompactionRunningReason,
        error: &SessionStructuredError,
    ) -> error::Result<()> {
        let session_id = session_id.to_owned();
        let message_id = message_id.to_owned();
        let error = error.clone();
        self.run(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(existing) = read_message(&tx, &message_id, &session_id)? else {
                return Ok(());
            };
            let time = match &existing {
                SessionMessageInfo::Compaction(SessionMessageCompaction::Running(r)) => r.time.clone(),
                _ => return Ok(()),
            };
            let failed =
                SessionMessageInfo::Compaction(SessionMessageCompaction::Failed(SessionMessageCompactionFailed {
                    r#type: Default::default(),
                    id: message_id.clone().into(),
                    metadata: None,
                    time,
                    status: Default::default(),
                    reason,
                    error,
                    cost: None,
                    tokens: None,
                }));
            tx.execute(
                "UPDATE session_message SET data = ?1 WHERE id = ?2 AND session_id = ?3",
                params![serde_json::to_string(&failed)?, message_id, session_id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(super) async fn messages(&self, id: &str) -> error::Result<Option<Vec<SessionMessageInfo>>> {
        self.list(id, "SELECT data FROM session_message WHERE session_id = ?1 ORDER BY seq DESC").await
    }

    /// One visible message by id within its session (`Session.message`): `None` when the
    /// session does not exist, `Some(None)` when the message does not exist in it.
    pub(super) async fn message(
        &self,
        id: &str,
        message_id: &str,
    ) -> error::Result<Option<Option<SessionMessageInfo>>> {
        let id = id.to_owned();
        let message_id = message_id.to_owned();
        self.run(move |db| {
            if read_session(db, &id)?.is_none() {
                return Ok(None);
            }
            let data: Option<String> = db
                .query_row(
                    "SELECT data FROM session_message WHERE session_id = ?1 AND id = ?2",
                    params![id, message_id],
                    |row| row.get(0),
                )
                .optional()?;
            match data {
                Some(data) => Ok(Some(Some(serde_json::from_str(&data)?))),
                None => Ok(Some(None)),
            }
        })
        .await
    }

    /// Active context messages (`Session.context` = `SessionHistory.load(.., "latest")`):
    /// every row from the latest completed compaction on, oldest first. Without any
    /// completed compaction this is the whole transcript.
    pub(super) async fn context(&self, id: &str) -> error::Result<Option<Vec<SessionMessageInfo>>> {
        let id = id.to_owned();
        self.run(move |db| {
            if read_session(db, &id)?.is_none() {
                return Ok(None);
            }
            let boundary: Option<i64> = db
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ?1 AND json_extract(data, '$.type') = 'compaction' AND json_extract(data, '$.status') = 'completed' ORDER BY seq DESC LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            let mut statement = match boundary {
                Some(_seq) => db.prepare(
                    "SELECT data FROM session_message WHERE session_id = ?1 AND seq >= ?2 ORDER BY seq ASC",
                )?,
                None => db.prepare("SELECT data FROM session_message WHERE session_id = ?1 ORDER BY seq ASC")?,
            };
            let mut rows = match boundary {
                Some(seq) => statement.query(params![id, seq])?,
                None => statement.query([&id])?,
            };
            let mut result: Vec<SessionMessageInfo> = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
            Ok(Some(result))
        })
        .await
    }

    /// One page of a session's messages,.porting TS `SessionStore.messageRows`:
    /// direction flips the requested order for `previous` pages (rows come back
    /// oldest-first within a backwards page), `cursor` anchors on a message `seq`,
    /// and `type` filters before pagination.
    pub(super) async fn messages_page(
        &self,
        id: &str,
        limit: usize,
        order: &str,
        message_type: Option<&str>,
        cursor: Option<(String, &str)>,
    ) -> error::Result<Option<Vec<SessionMessageInfo>>> {
        let id = id.to_owned();
        let order = order.to_owned();
        let message_type = message_type.map(ToOwned::to_owned);
        let cursor = cursor.map(|(cursor_id, direction)| (cursor_id, direction.to_owned()));
        self.run(move |db| {
            if read_session(db, &id)?.is_none() {
                return Ok(None);
            }
            let direction = cursor.as_ref().map(|(_, d)| d.as_str()).unwrap_or("next");
            let requested_order = order.as_str();
            let effective_order = if direction == "previous" {
                if requested_order == "asc" { "desc" } else { "asc" }
            } else {
                requested_order
            };
            let anchor_seq: Option<i64> = match &cursor {
                Some((cursor_id, _)) => db
                    .query_row(
                        "SELECT seq FROM session_message WHERE session_id = ?1 AND id = ?2",
                        params![id, cursor_id],
                        |row| row.get(0),
                    )
                    .optional()?,
                None => None,
            };
            if cursor.is_some() && anchor_seq.is_none() {
                return Ok(Some(Vec::new()));
            }
            let mut sql = String::from("SELECT data FROM session_message WHERE session_id = ?1");
            if let Some(seq) = anchor_seq {
                sql.push_str(if effective_order == "asc" { " AND seq > " } else { " AND seq < " });
                sql.push_str(&seq.to_string());
            }
            if let Some(message_type) = &message_type {
                sql.push_str(" AND json_extract(data, '$.type') = ");
                sql.push_str(&format!("'{message_type}'"));
            }
            sql.push_str(if effective_order == "asc" { " ORDER BY seq ASC" } else { " ORDER BY seq DESC" });
            sql.push_str(&format!(" LIMIT {limit}"));
            let mut statement = db.prepare(&sql)?;
            let mut rows = statement.query([&id])?;
            let mut result: Vec<SessionMessageInfo> = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
            if direction == "previous" {
                result.reverse();
            }
            Ok(Some(result))
        })
        .await
    }

    async fn list<T: DeserializeOwned + Send + 'static>(
        &self,
        id: &str,
        sql: &'static str,
    ) -> error::Result<Option<Vec<T>>> {
        let id = id.to_owned();
        self.run(move |db| {
            if read_session(db, &id)?.is_none() {
                return Ok(None);
            }
            let mut statement = db.prepare(sql)?;
            let mut rows = statement.query([&id])?;
            let mut result = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(serde_json::from_str(row.get_ref(0)?.as_str()?)?);
            }
            Ok(Some(result))
        })
        .await
    }
}

fn read_message(db: &Connection, message_id: &str, session_id: &str) -> error::Result<Option<SessionMessageInfo>> {
    let mut stmt = db.prepare("SELECT data FROM session_message WHERE session_id = ?1 AND id = ?2")?;
    let found = stmt.query_row(params![session_id, message_id], |row| row.get::<_, String>(0)).optional()?;
    match found {
        Some(data) => Ok(Some(serde_json::from_str(&data)?)),
        None => Ok(None),
    }
}

fn read_session(db: &Connection, id: &str) -> error::Result<Option<SessionInfo>> {
    let info: Option<String> =
        db.query_row("SELECT info FROM session_v2 WHERE id = ?1", [id], |row| row.get(0)).optional()?;
    info.map(|info| serde_json::from_str(&info).map_err(Into::into)).transpose()
}

/// TS `titlePattern`: `%`/`_` keep their LIKE meaning under GLOB (`*`/`?`), cased
/// letters become character classes, and GLOB metacharacters stay literal.
fn title_glob(search: &str) -> String {
    let mut pattern = String::from("*");
    for ch in search.chars() {
        match ch {
            '%' => pattern.push('*'),
            '_' => pattern.push('?'),
            _ => {
                let mut cases: Vec<char> = Vec::new();
                for form in [ch, ch.to_lowercase().next().unwrap_or(ch), ch.to_uppercase().next().unwrap_or(ch)] {
                    let mut buffer = [0u16; 2];
                    if form.encode_utf16(&mut buffer).len() == 1 && !cases.contains(&form) {
                        cases.push(form);
                    }
                }
                if cases.len() > 1 {
                    pattern.push('[');
                    for case in cases {
                        pattern.push(case);
                    }
                    pattern.push(']');
                } else if "*?[".contains(ch) {
                    pattern.push('[');
                    pattern.push(ch);
                    pattern.push(']');
                } else {
                    pattern.push(ch);
                }
            }
        }
    }
    pattern.push('*');
    pattern
}

/// TS `SessionCwdStore.writeStored(readStored(existing).cwd, incoming)`: the
/// public metadata replaces the stored one, except the experimental cwd value
/// always comes from the currently stored one (dropped when absent).
fn merged_metadata(
    existing: Option<&opencode_api_types::SessionMetadata>,
    incoming: opencode_api_types::SessionMetadata,
) -> opencode_api_types::SessionMetadata {
    let mut next = incoming;
    next.shift_remove(EXPERIMENTAL_CWD_KEY);
    if let Some(cwd) = existing.and_then(|metadata| metadata.get(EXPERIMENTAL_CWD_KEY).cloned()) {
        next.insert(EXPERIMENTAL_CWD_KEY.to_owned(), cwd);
    }
    next
}

#[cfg(test)]
mod tests {
    use opencode_api_types::{SessionInboxDelivery, SessionInboxUserPayload, tag};
    use opencode_util::temp::tempdir;

    use super::*;

    #[tokio::test]
    async fn concurrent_retries_keep_one_pending_record_and_no_visible_message() {
        let root = tempdir().unwrap();
        let path = root.path().join("preview.sqlite");
        let store = Store::open_path(&path).unwrap();
        let peer = Store::open_path(&path).unwrap();
        let session = store.create(SessionInfo { id: "ses_test".into(), ..Default::default() }).await.unwrap();
        let other = store.create(SessionInfo { id: "ses_other".into(), ..Default::default() }).await.unwrap();
        let a = SessionInboxUser {
            id: "msg_test".into(),
            session_id: session.id.clone(),
            time: Default::default(),
            r#type: tag::User,
            payload: SessionInboxUserPayload { text: "first".into(), ..Default::default() },
            delivery: SessionInboxDelivery::Steer,
        };
        let mut b = a.clone();
        b.payload.text = "retry".into();
        b.delivery = SessionInboxDelivery::Queue;
        let (one, two) = tokio::join!(store.admit(a.clone()), peer.admit(b));
        let (Ok(one), Ok(two)) = (one.unwrap(), two.unwrap()) else {
            panic!("both callers must see the admitted item")
        };
        assert_eq!(one, two);
        assert!(matches!(
            store.admit(SessionInboxUser { session_id: other.id, ..a }).await.unwrap(),
            Err(Rejection::Conflict)
        ));
        assert_eq!(store.get(&session.id.0).await.unwrap().unwrap().time.updated, one.time.created);
        assert_eq!(store.inbox(&session.id.0).await.unwrap().unwrap(), [one]);
        assert!(store.messages(&session.id.0).await.unwrap().unwrap().is_empty());
    }

    #[test]
    fn rejects_an_existing_non_preview_database() {
        let root = tempdir().unwrap();
        let path = root.path().join("other.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY)").unwrap();
        drop(db);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert!(Store::open_path(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
