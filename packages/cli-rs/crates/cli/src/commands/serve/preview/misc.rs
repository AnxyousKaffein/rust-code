//! Remaining small groups: artifacts (local provider only, empty),
//! space (in-memory key/value sync), rpc (no plugin RPCs registered) and
//! server pairing (single-use codes redeemable for a session token).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine as _;
use http_body_util::{BodyExt as _, Full};
use hyper::Response;
use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, LOCATION, SET_COOKIE,
    X_CONTENT_TYPE_OPTIONS,
};
use opencode_api_types::{
    ArtifactNotFoundError, FileNotFoundError, ForbiddenError, InvalidRequestError, ProviderNotFoundError, RpcError,
    RpcInternalError, RpcInternalErrorType, TaggedError, UnauthorizedError,
};
use opencode_util::error;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::event_bus::EventBus;
use super::flag;
use super::session_store::{ArtifactRow, Store};
use super::{json, location};

// ---------------------------------------------------------------- artifacts

fn artifact_not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        ArtifactNotFoundError {
            tag: ArtifactNotFoundError::TAG.into(),
            artifact_id: id.to_owned(),
            message: format!("Artifact not found: {id}"),
        },
    )
}

fn provider_not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        ProviderNotFoundError {
            tag: ProviderNotFoundError::TAG.into(),
            provider_id: id.to_owned(),
            message: format!("Artifact provider not found: {id}"),
        },
    )
}

fn artifact_invalid(message: String, field: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message,
            kind: Some("artifact_invalid".into()),
            field: Some(field.to_owned()),
        },
    )
}

fn artifacts_disabled() -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::FORBIDDEN,
        ForbiddenError {
            tag: ForbiddenError::TAG.into(),
            message: "Artifacts are disabled; set experimental.artifacts in config".into(),
        },
    )
}

async fn located(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<Result<(opencode_api_types::LocationPublicRef, String), (StatusCode, Bytes)>> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return Ok(Err(location::lookup_error("artifacts lookup", location_ref, error)?));
    }
    let project = super::startup::resolve_and_persist(store, &root).await?;
    Ok(Ok((location_ref, project.id.0)))
}

/// Every artifact route needs `experimental.artifacts` in the resolved Location.
async fn require_enabled(root_or_project: &str) -> error::Result<Option<(StatusCode, Bytes)>> {
    if flag::enabled(root_or_project, "artifacts").await { Ok(None) } else { Ok(Some(artifacts_disabled()?)) }
}

fn artifacts_root() -> error::Result<PathBuf> {
    let paths = opencode_local::paths::Paths::from_env()?;
    Ok(paths.data.join("artifacts"))
}

fn item_dir(id: &str) -> error::Result<PathBuf> {
    Ok(artifacts_root()?.join(id))
}

fn view_url(id: &str) -> String {
    format!("/api/experimental/artifacts/{}/view/", opencode_api_types::js::encode_component(id))
}

fn row_info(row: &ArtifactRow) -> opencode_api_types::ArtifactInfo {
    opencode_api_types::ArtifactInfo {
        id: row.id.clone().into(),
        provider: row.provider.clone(),
        session_id: row.session_id.clone().map(Into::into),
        title: row.title.clone(),
        entry: row.entry.clone(),
        url: row.url.clone(),
        visibility: serde_json::from_value::<opencode_api_types::ArtifactVisibility>(
            row.visibility.as_ref().map(|value| serde_json::json!(value)).unwrap_or(serde_json::Value::Null),
        )
        .ok(),
        time: opencode_api_types::ArtifactTime { created: row.time_created as f64, updated: row.time_updated as f64 },
    }
}

fn manifest_of(row: &ArtifactRow) -> serde_json::Value {
    serde_json::from_str(&row.manifest_json)
        .unwrap_or_else(|_| serde_json::json!({ "spa": false, "bindings": [], "crons": [] }))
}

fn row_of(
    project_id: &str,
    directory: &str,
    id: &str,
    session_id: Option<String>,
    title: String,
    entry: String,
    url: String,
    visibility: Option<String>,
    manifest: &serde_json::Value,
    created: i64,
    updated: i64,
) -> ArtifactRow {
    ArtifactRow {
        id: id.to_owned(),
        project_id: project_id.to_owned(),
        session_id,
        directory: directory.to_owned(),
        provider: "local".to_owned(),
        title,
        entry,
        url,
        visibility,
        destination: Some("local".to_owned()),
        manifest_json: serde_json::to_string(manifest).unwrap_or_default(),
        receipt_json: None,
        time_created: created,
        time_updated: updated,
    }
}

/// TS `normalizePath`: backslashes become slashes, leading `./` and `/` are stripped,
/// then empty/dot segments are refused.
fn normalize_path(raw: &str) -> Result<String, String> {
    let mut trimmed = raw.replace('\\', "/");
    while let Some(stripped) = trimmed.strip_prefix("./") {
        trimmed = stripped.to_owned();
    }
    while let Some(stripped) = trimmed.strip_prefix('/') {
        trimmed = stripped.to_owned();
    }
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!(
            "Invalid artifact file path: {}",
            serde_json::to_string(raw).unwrap_or_else(|_| "\"\"".into())
        ));
    }
    if trimmed.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(format!(
            "Artifact file path must stay relative: {}",
            serde_json::to_string(raw).unwrap_or_else(|_| "\"\"".into())
        ));
    }
    Ok(trimmed)
}

fn normalize_files(
    files: &indexmap::IndexMap<String, String>,
) -> Result<Vec<(String, Vec<u8>)>, (String, &'static str)> {
    if files.is_empty() {
        return Err(("Artifact must include at least one file".into(), "files"));
    }
    let mut normalized = Vec::new();
    for (raw, content) in files {
        match normalize_path(raw) {
            Ok(clean) => normalized.push((clean, content.as_bytes().to_vec())),
            Err(reason) => return Err((reason, "files")),
        }
    }
    Ok(normalized)
}

const MANIFEST_FILE: &str = "artifact.json";

#[derive(Deserialize, Default)]
struct ManifestDeclared {
    #[serde(default)]
    assets: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    spa: Option<bool>,
    #[serde(default)]
    bindings: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    crons: Option<Vec<serde_json::Value>>,
}

struct Bundle {
    entry: String,
    manifest: serde_json::Value,
    assets: Vec<(String, Vec<u8>)>,
    published: Vec<(String, Vec<u8>)>,
    needs_spa: bool,
    needs_server: bool,
    needs_bindings: Vec<String>,
    needs_cron: bool,
}

fn within(root: &str, path: &str) -> bool {
    path == root || path.starts_with(&format!("{root}/"))
}

fn resolve_entry(files: &[(String, Vec<u8>)], requested: Option<&str>) -> Result<String, (String, &'static str)> {
    let has = |path: &str| files.iter().any(|(key, _)| key == path);
    if let Some(requested) = requested {
        let clean = normalize_path(requested).map_err(|reason| (reason, "files"))?;
        if has(&clean) {
            return Ok(clean);
        }
        return Err((format!("Entry file not found in files: {clean}"), "entry"));
    }
    if has("index.html") {
        return Ok("index.html".to_owned());
    }
    if has("index.md") {
        return Ok("index.md".to_owned());
    }
    if files.len() == 1 {
        return Ok(files[0].0.clone());
    }
    Err(("Include \"index.html\" or \"index.md\", or specify \"entry\" when publishing multiple files".into(), "entry"))
}

/// TS `readBundle` subset for the local (static-only) provider.
fn read_bundle(
    files: &[(String, Vec<u8>)],
    requested: Option<&str>,
    previous_entry: Option<&str>,
) -> Result<Bundle, (String, &'static str)> {
    let find = |path: &str| files.iter().find(|(key, _)| key == path).map(|(_, bytes)| bytes.clone());
    let Some(raw) = find(MANIFEST_FILE) else {
        let entry =
            resolve_entry(files, requested.or_else(|| previous_entry.filter(|previous| find(previous).is_some())))?;
        return Ok(Bundle {
            entry,
            manifest: serde_json::json!({ "spa": false, "bindings": [], "crons": [] }),
            assets: files.to_vec(),
            published: files.to_vec(),
            needs_spa: false,
            needs_server: false,
            needs_bindings: Vec::new(),
            needs_cron: false,
        });
    };
    let text = String::from_utf8_lossy(&raw).into_owned();
    let declared: ManifestDeclared =
        serde_json::from_str(&text).map_err(|error| (format!("Invalid artifact.json: {error}"), "files"))?;
    let assets = match &declared.assets {
        Some(value) => Some(normalize_path(value).map_err(|reason| (reason, "files"))?),
        None => None,
    };
    let server = match &declared.server {
        Some(value) => Some(normalize_path(value).map_err(|reason| (reason, "files"))?),
        None => None,
    };
    let migrations: Vec<String> = declared
        .bindings
        .as_ref()
        .map(|bindings| {
            bindings
                .iter()
                .flat_map(|binding| {
                    binding
                        .get("migrations")
                        .and_then(serde_json::Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .map(ToOwned::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let migrations: Result<Vec<String>, (String, &'static str)> =
        migrations.iter().map(|root| normalize_path(root).map_err(|reason| (reason, "files"))).collect();
    let migrations = migrations?;
    let invalid = |reason: String| (reason, "files");
    if assets.is_none() && server.is_none() {
        return Err(invalid("artifact.json must name an assets folder, a server bundle, or both".into()));
    }
    let binding_kinds: Vec<String> = declared
        .bindings
        .as_ref()
        .map(|bindings| {
            bindings
                .iter()
                .filter_map(|b| b.get("kind").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let has_bindings = !binding_kinds.is_empty();
    let has_crons = declared.crons.as_ref().is_some_and(|crons| !crons.is_empty());
    if server.is_none() && (has_bindings || has_crons) {
        return Err(invalid("artifact.json's bindings and crons need a server bundle".into()));
    }
    let mut roots: Vec<String> = Vec::new();
    if let Some(value) = &assets {
        roots.push(value.clone());
    }
    if let Some(value) = &server {
        roots.push(value.clone());
    }
    roots.extend(migrations.iter().cloned());
    roots.push(MANIFEST_FILE.to_owned());
    for (index, a) in roots.iter().enumerate() {
        for b in roots.iter().skip(index + 1) {
            if within(a, b) || within(b, a) {
                return Err(invalid(format!(
                    "artifact.json's {a} and {b} overlap; keep assets, server and migrations apart"
                )));
            }
        }
    }
    let asset_files: Vec<(String, Vec<u8>)> = match &assets {
        Some(root) => files
            .iter()
            .filter_map(|(path, bytes)| {
                path.strip_prefix(&format!("{root}/")).map(|rest| (rest.to_owned(), bytes.clone()))
            })
            .collect(),
        None => Vec::new(),
    };
    if assets.is_some() && asset_files.is_empty() {
        return Err(invalid("artifact.json's assets folder has no files".into()));
    }
    if let Some(server) = &server
        && find(server).is_none()
    {
        return Err(invalid("artifact.json's server bundle is missing".into()));
    }
    for root in &migrations {
        if !files.iter().any(|(path, _)| path.starts_with(&format!("{root}/"))) {
            return Err(invalid(format!("artifact.json's migrations folder {root} has no files")));
        }
    }
    let spa = declared.spa.unwrap_or(false);
    if spa && !asset_files.iter().any(|(path, _)| path == "index.html") {
        let folder = assets.as_deref().unwrap_or("its assets folder");
        return Err(invalid(format!("A single-page app needs {folder}/index.html")));
    }
    let entry = if spa {
        "index.html".to_owned()
    } else if assets.is_none() {
        server.clone().unwrap_or_else(|| MANIFEST_FILE.to_owned())
    } else {
        resolve_entry(
            &asset_files,
            requested
                .or_else(|| previous_entry.filter(|previous| asset_files.iter().any(|(path, _)| path == previous))),
        )?
    };
    let server_files: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter(|(path, _)| {
            server.as_ref().is_some_and(|root| within(root, path)) || migrations.iter().any(|root| within(root, path))
        })
        .cloned()
        .collect();
    let published: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter(|(path, _)| {
            path == MANIFEST_FILE
                || assets.as_ref().is_some_and(|root| within(root, path))
                || server_files.iter().any(|(key, _)| key == path)
        })
        .cloned()
        .collect();
    let mut manifest = serde_json::json!({
        "spa": spa,
        "bindings": declared.bindings.clone().unwrap_or_default(),
        "crons": declared.crons.clone().unwrap_or_default(),
    });
    if let Some(value) = &assets {
        manifest["assets"] = serde_json::json!(value);
    }
    if let Some(value) = &server {
        manifest["server"] = serde_json::json!(value);
    }
    Ok(Bundle {
        entry,
        manifest,
        assets: asset_files,
        published,
        needs_spa: spa,
        needs_server: server.is_some(),
        needs_bindings: binding_kinds,
        needs_cron: has_crons,
    })
}

fn require_support(bundle: &Bundle, visibility: &str) -> error::Result<Option<(StatusCode, Bytes)>> {
    let mut needs: Vec<String> = Vec::new();
    if !bundle.assets.is_empty() {
        needs.push("static".into());
    }
    if bundle.needs_spa {
        needs.push("spa".into());
    }
    if bundle.needs_server {
        needs.push("server-code".into());
    }
    needs.extend(bundle.needs_bindings.iter().cloned());
    if bundle.needs_cron {
        needs.push("cron".into());
    }
    let capabilities = ["static"];
    let lacks: Vec<String> = needs.iter().filter(|need| !capabilities.contains(&need.as_str())).cloned().collect();
    let audience_ok = visibility == "local";
    if lacks.is_empty() && audience_ok {
        return Ok(None);
    }
    let mut missing = lacks;
    if !audience_ok {
        missing.push(format!("{visibility} artifacts"));
    }
    let capable = if !needs.is_empty() || !audience_ok { Vec::new() } else { vec!["local"] };
    let suffix = if capable.is_empty() {
        "No active provider can.".to_owned()
    } else {
        format!("Active providers that can: {}.", capable.join(", "))
    };
    let _ = capabilities;
    Ok(Some(artifact_invalid(
        format!("Provider local can't publish this artifact: it doesn't support {}. {}", missing.join(", "), suffix),
        "provider",
    )?))
}

async fn write_snapshot(id: &str, files: &[(String, Vec<u8>)]) -> error::Result<()> {
    let dir = item_dir(id)?;
    if let Some(parent) = dir.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let nonce = opencode_local::id::v4();
    let staging = dir.with_extension(format!("staging-{nonce}"));
    let backup = dir.with_extension(format!("backup-{nonce}"));
    tokio::fs::create_dir_all(&staging).await?;
    for (relative, bytes) in files {
        let target = staging.join(relative);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(target, bytes).await?;
    }
    let had_existing = tokio::fs::try_exists(&dir).await.unwrap_or(false);
    if had_existing {
        tokio::fs::rename(&dir, &backup).await?;
    }
    if let Err(error) = tokio::fs::rename(&staging, &dir).await {
        if had_existing {
            let _ = tokio::fs::rename(&backup, &dir).await;
        }
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(error.into());
    }
    if had_existing {
        let _ = tokio::fs::remove_dir_all(&backup).await;
    }
    Ok(())
}

async fn read_snapshot(id: &str) -> error::Result<BTreeMap<String, Vec<u8>>> {
    let dir = item_dir(id)?;
    let mut out = BTreeMap::new();
    async fn walk(
        base: &Path,
        current: PathBuf,
        prefix: &str,
        out: &mut BTreeMap<String, Vec<u8>>,
    ) -> std::io::Result<()> {
        let mut entries = tokio::fs::read_dir(&current).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            let path = entry.path();
            if path.is_dir() {
                Box::pin(walk(base, path, &relative, out)).await?;
            } else if path.is_file() {
                out.insert(relative, tokio::fs::read(path).await?);
            }
        }
        Ok(())
    }
    if tokio::fs::try_exists(&dir).await.unwrap_or(false) {
        let _ = walk(&dir, dir.clone(), "", &mut out).await;
    }
    Ok(out)
}

fn inline_files(
    files: &BTreeMap<String, Vec<u8>>,
    entry: &str,
) -> (indexmap::IndexMap<String, String>, indexmap::IndexMap<String, f64>) {
    let mut ordered: Vec<(&String, &Vec<u8>)> = files.iter().collect();
    ordered.sort_by(|a, b| {
        let priority = |path: &str| if path == entry { 0 } else { 1 };
        priority(a.0).cmp(&priority(b.0)).then_with(|| a.0.cmp(b.0))
    });
    let mut content = indexmap::IndexMap::new();
    let mut omitted = indexmap::IndexMap::new();
    let mut total: usize = 0;
    for (path, bytes) in ordered {
        if bytes.len() > 64 * 1024 || total + bytes.len() > 256 * 1024 || std::str::from_utf8(bytes).is_err() {
            omitted.insert(path.clone(), bytes.len() as f64);
            continue;
        }
        content.insert(path.clone(), String::from_utf8_lossy(bytes).into_owned());
        total += bytes.len();
    }
    (content, omitted)
}

fn detect_mime(file_path: &str, bytes: &[u8]) -> String {
    let extension = file_path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let by_name: Option<&'static str> = match extension.as_str() {
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "js" | "mjs" => Some("text/javascript"),
        "json" => Some("application/json"),
        "txt" => Some("text/plain"),
        "md" => Some("text/markdown"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        "pdf" => Some("application/pdf"),
        "wasm" => Some("application/wasm"),
        "xml" => Some("application/xml"),
        _ => None,
    };
    match by_name {
        Some(mime)
            if mime.starts_with("text/")
                || matches!(mime, "application/javascript" | "text/javascript" | "application/json") =>
        {
            format!("{mime}; charset=utf-8")
        }
        Some(mime) => mime.to_owned(),
        None => sniff_mime(bytes).unwrap_or_else(|| "application/octet-stream".to_owned()),
    }
}

fn sniff_mime(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png".into())
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg".into())
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif".into())
    } else if bytes.starts_with(b"%PDF") {
        Some("application/pdf".into())
    } else {
        None
    }
}

#[derive(Deserialize)]
struct ArtifactCreateInput {
    title: String,
    files: indexmap::IndexMap<String, String>,
    #[serde(default, deserialize_with = "present_opt")]
    entry: Option<String>,
    #[serde(default, deserialize_with = "present_opt")]
    provider: Option<String>,
    #[serde(default, deserialize_with = "present_opt")]
    visibility: Option<String>,
    #[serde(default, deserialize_with = "present_opt")]
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct ArtifactUpdateInput {
    #[serde(default, deserialize_with = "present_opt")]
    title: Option<String>,
    files: indexmap::IndexMap<String, String>,
    #[serde(default, deserialize_with = "present_opt")]
    entry: Option<String>,
    #[serde(default, deserialize_with = "present_opt")]
    session_id: Option<String>,
}

fn present_opt<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

fn query_params(query: Option<&str>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn query_value<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// `GET /api/experimental/artifacts/providers`: the local provider is default.
pub(super) async fn artifact_providers(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": [{
                        "id": "local",
                        "name": "Local",
                        "capabilities": ["static"],
                        "audiences": ["local"],
                        "defaultAudience": "local",
                        "default": true,
                    }],
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/experimental/artifacts`
pub(super) async fn artifact_list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            let params = query_params(query);
            let session_id = query_value(&params, "sessionID");
            if let Some(session_id) = session_id
                && store.get(session_id).await?.is_none()
            {
                return super::permission::missing_session_reply(session_id);
            }
            let provider = query_value(&params, "provider");
            let rows = store.artifact_list(&project_id, session_id, provider).await?;
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": rows.iter().map(row_info).collect::<Vec<_>>(),
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/experimental/artifacts/:artifactID`
pub(super) async fn artifact_get(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            let Some(row) = store.artifact_row(&project_id, id).await? else {
                return artifact_not_found(id);
            };
            let files = read_snapshot(id).await?;
            let (inline, omitted) = inline_files(&files, &row.entry);
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": { "info": row_info(&row), "files": inline, "omitted": omitted, "source": "snapshot" },
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/artifacts`
pub(super) async fn artifact_create(
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            let input: ArtifactCreateInput = match decode(body).await {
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
            if let Some(session_id) = &input.session_id
                && store.get(session_id).await?.is_none()
            {
                return super::permission::missing_session_reply(session_id);
            }
            let title = input.title.trim().to_owned();
            if title.is_empty() {
                return artifact_invalid("Artifact title must not be empty".into(), "title");
            }
            let files = match normalize_files(&input.files) {
                Ok(files) => files,
                Err((reason, field)) => return artifact_invalid(reason, field),
            };
            let bundle = match read_bundle(&files, input.entry.as_deref(), None) {
                Ok(bundle) => bundle,
                Err((reason, field)) => return artifact_invalid(reason, field),
            };
            let provider = input.provider.as_deref().unwrap_or("local");
            if provider != "local" {
                return provider_not_found(provider);
            }
            let visibility = input.visibility.clone().unwrap_or_else(|| "local".to_owned());
            if let Some(reply) = require_support(&bundle, &visibility)? {
                return Ok(reply);
            }
            let id = format!("art_{}", opencode_api::id::ascending());
            let now = opencode_util::time::now_ms() as i64;
            let manifest = bundle.manifest.clone();
            let published = bundle.published.clone();
            let entry = bundle.entry.clone();
            write_snapshot(&id, &published).await?;
            let row = row_of(
                &project_id,
                &location_ref.directory.0,
                &id,
                input.session_id.clone(),
                title,
                entry,
                view_url(&id),
                Some(visibility),
                &manifest,
                now,
                now,
            );
            store.artifact_insert(&row).await?;
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": row_info(&row),
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `PATCH /api/experimental/artifacts/:artifactID`
pub(super) async fn artifact_update(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            let input: ArtifactUpdateInput = match decode(body).await {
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
            if let Some(session_id) = &input.session_id
                && store.get(session_id).await?.is_none()
            {
                return super::permission::missing_session_reply(session_id);
            }
            let Some(existing) = store.artifact_row(&project_id, id).await? else {
                return artifact_not_found(id);
            };
            let title = match &input.title {
                Some(value) => value.trim().to_owned(),
                None => existing.title.clone(),
            };
            if title.is_empty() {
                return artifact_invalid("Artifact title must not be empty".into(), "title");
            }
            let supplied = match normalize_files(&input.files) {
                Ok(files) => files,
                Err((reason, field)) => return artifact_invalid(reason, field),
            };
            let previous = read_snapshot(id).await?;
            let (_, previous_omitted) = inline_files(&previous, &snapshot_entry(&existing));
            let existing_manifest = manifest_of(&existing);
            let previous_had_manifest = previous.contains_key(MANIFEST_FILE);
            let supplied_manifest = supplied.iter().find(|(path, _)| path == MANIFEST_FILE);
            let assets_value = existing_manifest.get("assets").and_then(serde_json::Value::as_str);
            let same_layout = match supplied_manifest {
                None => !previous_had_manifest,
                Some((_, bytes)) => {
                    if !previous_had_manifest || assets_value.is_none() {
                        false
                    } else {
                        let declared: Result<ManifestDeclared, _> = serde_json::from_slice(bytes);
                        matches!(declared, Ok(value) if value.assets.as_deref() == assets_value)
                    }
                }
            };
            let mut merged: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            if same_layout {
                for (path, bytes) in &previous {
                    if previous_omitted.contains_key(path)
                        && assets_value.is_none_or(|root| path.starts_with(&format!("{root}/")))
                    {
                        merged.insert(path.clone(), bytes.clone());
                    }
                }
            }
            for (path, bytes) in supplied {
                merged.insert(path, bytes);
            }
            let files: Vec<(String, Vec<u8>)> = merged.into_iter().collect();
            let bundle = match read_bundle(&files, input.entry.as_deref(), Some(&existing.entry)) {
                Ok(bundle) => bundle,
                Err((reason, field)) => return artifact_invalid(reason, field),
            };
            let visibility = existing.visibility.clone().unwrap_or_else(|| "local".to_owned());
            if let Some(reply) = require_support(&bundle, &visibility)? {
                return Ok(reply);
            }
            let now = opencode_util::time::now_ms() as i64;
            let session_id = input.session_id.clone().or_else(|| existing.session_id.clone());
            let mut row = existing.clone();
            row.session_id = session_id;
            row.title = title;
            row.entry = bundle.entry.clone();
            row.manifest_json = serde_json::to_string(&bundle.manifest).unwrap_or_default();
            row.url = if row.url.is_empty() { view_url(id) } else { row.url.clone() };
            row.visibility = Some(visibility);
            row.time_updated = now;
            write_snapshot(id, &bundle.published).await?;
            store.artifact_update_row(&row).await?;
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": row_info(&row),
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

fn snapshot_entry(row: &ArtifactRow) -> String {
    match manifest_of(row).get("assets").and_then(serde_json::Value::as_str) {
        Some(assets) => format!("{assets}/{}", row.entry),
        None => row.entry.clone(),
    }
}

/// `DELETE /api/experimental/artifacts/:artifactID`
pub(super) async fn artifact_remove(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((_, project_id)) => {
            if let Some(reply) = require_enabled(&project_id).await? {
                return Ok(reply);
            }
            let Some(_row) = store.artifact_row(&project_id, id).await? else {
                return artifact_not_found(id);
            };
            if let Ok(dir) = item_dir(id) {
                let _ = tokio::fs::remove_dir_all(dir).await;
            }
            store.artifact_delete(id).await?;
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/experimental/artifacts/:artifactID/view/*`
pub(super) async fn artifact_view(
    id: &str,
    subpath: Option<&str>,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<Response<super::PreviewBody>> {
    let (location_ref, root) = location::requested(query, directory)?;
    let _ = location_ref;
    if let Err(error) = location::readable(&root) {
        let (status, body) = location::lookup_error("artifacts lookup", location_ref, error)?;
        return Ok(error_response(status, body));
    }
    let project = super::startup::resolve_and_persist(store, &root).await?;
    let project_id = project.id.0;
    if let Some(reply) = require_enabled(&project_id).await? {
        return Ok(error_response(reply.0, reply.1));
    }
    let Some(row) = store.artifact_row(&project_id, id).await? else {
        let (status, body) = artifact_not_found(id)?;
        return Ok(error_response(status, body));
    };
    if row.provider != "local" {
        let (status, body) = artifact_invalid(
            format!("Artifact {id} is hosted by provider \"{}\", not the local server", row.provider),
            "artifactID",
        )?;
        return Ok(error_response(status, body));
    }
    if subpath.is_none() {
        let _ = row;
        return Ok(Response::builder()
            .header(
                LOCATION,
                format!("/api/experimental/artifacts/{}/view/", opencode_api_types::js::encode_component(id)),
            )
            .status(StatusCode::PERMANENT_REDIRECT)
            .body(Full::default().boxed_unsync())?);
    }
    let requested = match subpath {
        Some(value) if !value.trim().is_empty() => match normalize_path(value) {
            Ok(clean) => clean,
            Err(reason) => {
                let (status, body) = artifact_invalid(reason, "files")?;
                return Ok(error_response(status, body));
            }
        },
        _ => row.entry.clone(),
    };
    let manifest = manifest_of(&row);
    let assets_root = manifest.get("assets").and_then(serde_json::Value::as_str).unwrap_or("");
    let mut target = item_dir(id)?;
    if !assets_root.is_empty() {
        target = target.join(assets_root);
    }
    target = target.join(&requested);
    if !target.is_file() {
        let (status, body) = json(
            StatusCode::NOT_FOUND,
            FileNotFoundError {
                tag: FileNotFoundError::TAG.into(),
                path: requested.clone(),
                message: format!("Artifact file not found: {requested}"),
            },
        )?;
        return Ok(error_response(status, body));
    }
    let bytes = tokio::fs::read(&target).await?;
    let mime = detect_mime(&requested, &bytes);
    Ok(Response::builder()
        .header(CONTENT_TYPE, mime)
        .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(CACHE_CONTROL, "private, no-cache")
        .header(CONTENT_SECURITY_POLICY, "sandbox allow-scripts")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .status(StatusCode::OK)
        .body(Full::new(Bytes::from(bytes)).boxed_unsync())?)
}

fn error_response(status: StatusCode, body: Bytes) -> Response<super::PreviewBody> {
    Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .status(status)
        .body(Full::new(body).boxed_unsync())
        .unwrap_or_else(|_| Response::new(Full::default().boxed_unsync()))
}

// ---------------------------------------------------------------- space

fn parse_cursor(epoch: &str, cursor: &str) -> Option<(i64, Option<i64>)> {
    let rest = cursor.strip_prefix(&format!("{epoch}."))?;
    let parts: Vec<&str> = rest.split('.').collect();
    if parts.len() > 2 || parts.iter().any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let since: i64 = parts[0].parse().ok()?;
    let head = if parts.len() == 2 { Some(parts[1].parse().ok()?) } else { None };
    Some((since, head))
}

fn valid_space_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn space_invalid(message: String, field: Option<&str>) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message,
            kind: None,
            field: field.map(ToOwned::to_owned),
        },
    )
}

fn stream_not_found() -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: "No open event stream has this ID".into(),
            kind: Some("stream_not_found".into()),
            field: Some("stream".into()),
        },
    )
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct ChangeInput {
    space: String,
    key: String,
    value: Option<String>,
}

#[derive(Deserialize)]
struct WriteInput {
    changes: Vec<ChangeInput>,
}

/// `POST /api/experimental/space/write`
pub(super) async fn space_write(body: Incoming, store: &Store, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    let input: WriteInput = match decode(body).await {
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
    if input.changes.is_empty() || input.changes.len() > 1024 {
        return space_invalid("Expected between 1 and 1024 changes".into(), Some("changes"));
    }
    let total_bytes: usize =
        input.changes.iter().map(|change| change.value.as_ref().map(|value| value.len()).unwrap_or(0)).sum();
    if total_bytes > 1024 * 1024 {
        return space_invalid("Values exceed 1 MiB of UTF-8 in total".into(), Some("changes"));
    }
    for change in &input.changes {
        if !valid_space_name(&change.space) {
            return space_invalid(format!("Invalid space name: {}", change.space), Some("space"));
        }
        if change.key.is_empty() || change.key.len() > 1024 {
            return space_invalid("Invalid key".into(), Some("key"));
        }
    }
    let epoch = store.space_epoch().await?;
    let changes: Vec<(String, String, Option<String>)> =
        input.changes.iter().map(|change| (change.space.clone(), change.key.clone(), change.value.clone())).collect();
    let written = store.space_write(&changes).await?;
    let created = opencode_util::time::now_ms() as f64;
    for (space, key, value, revision) in &written {
        let payload = match value {
            Some(text) => serde_json::json!({
                "id": format!("evt_{}", opencode_api::id::ascending()),
                "created": created,
                "type": "experimental.space.updated",
                "data": { "space": space, "key": key, "value": text, "revision": revision },
            }),
            None => serde_json::json!({
                "id": format!("evt_{}", opencode_api::id::ascending()),
                "created": created,
                "type": "experimental.space.deleted",
                "data": { "space": space, "key": key, "revision": revision },
            }),
        };
        if let Ok(text) = serde_json::to_string(&payload) {
            // Live space changes reach only streams subscribed to that space
            // (`SpaceStore.deliver`), never the broadcast.
            bus.publish_space(space, text);
        }
    }
    let mut order: Vec<String> = Vec::new();
    for change in &input.changes {
        if !order.contains(&change.space) {
            order.push(change.space.clone());
        }
    }
    let mut spaces = Vec::new();
    for space in order {
        let revision = written
            .iter()
            .rev()
            .find(|(written_space, _, _, _)| *written_space == space)
            .map(|(_, _, _, revision)| *revision)
            .unwrap_or_else(|| 0);
        let head = if revision == 0 { store.space_head(&space).await? } else { revision };
        spaces.push(serde_json::json!({
            "space": space,
            "revision": head,
            "cursor": format!("{epoch}.{head}"),
        }));
    }
    json(StatusCode::OK, serde_json::json!({ "spaces": spaces }))
}

#[derive(Deserialize)]
struct SyncSpaceInput {
    space: String,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct SyncInput {
    spaces: Vec<SyncSpaceInput>,
}

struct Page {
    value: serde_json::Value,
    used: i64,
}

/// One sync page (`SpaceStore.page` subset).
async fn space_page(
    store: &Store,
    epoch: &str,
    space: &str,
    cursor: Option<&str>,
    limit: usize,
) -> error::Result<Page> {
    let head = store.space_head(space).await?;
    let floor = store.space_floor(space).await?;
    let position = cursor.and_then(|value| parse_cursor(epoch, value));
    // Snapshot continuation cursor carries `.head`: pages read live rows in (since, head].
    if let Some((since, Some(until))) = position {
        let rows = store.space_live_rows(space, since, until, limit + 1).await?;
        let more = rows.len() > limit;
        let kept: Vec<_> = rows.into_iter().take(limit).collect();
        let revision = if more { kept.last().map(|row| row.2).unwrap_or(since) } else { until };
        let next = if more {
            Some(format!("{epoch}.{revision}.{until}"))
        } else if head > until {
            Some(format!("{epoch}.{until}"))
        } else {
            None
        };
        let entries: Vec<serde_json::Value> =
            kept.iter().map(|(key, value, _)| serde_json::json!({ "key": key, "value": value })).collect();
        let used = entries.len() as i64;
        return Ok(Page {
            value: serde_json::json!({
                "type": "snapshot", "space": space, "epoch": epoch, "revision": revision,
                "entries": entries, "cursor": format!("{epoch}.{revision}"), "next": next,
            }),
            used,
        });
    }
    if let Some((since, None)) = position
        && since <= head
        && floor <= since
    {
        // Delta when every deletion since is still held (floor check approximates purged tombstones).
        let rows = store.space_rows_after(space, since, limit + 1).await?;
        let more = rows.len() > limit;
        let kept: Vec<_> = rows.into_iter().take(limit).collect();
        let revision = kept.last().map(|row| row.2).unwrap_or(since);
        let entries: Vec<serde_json::Value> = kept
            .iter()
            .filter_map(|(key, value, _)| value.clone().map(|text| serde_json::json!({ "key": key, "value": text })))
            .collect();
        let deleted: Vec<serde_json::Value> =
            kept.iter().filter(|(_, value, _)| value.is_none()).map(|(key, _, _)| serde_json::json!(key)).collect();
        let used = (entries.len() + deleted.len()) as i64;
        return Ok(Page {
            value: serde_json::json!({
                "type": "delta", "space": space, "epoch": epoch, "revision": revision,
                "entries": entries, "deleted": deleted,
                "cursor": format!("{epoch}.{revision}"),
                "next": more.then(|| format!("{epoch}.{revision}")),
            }),
            used,
        });
    }
    // Snapshot from 0..head.
    let rows = store.space_live_rows(space, 0, head, limit + 1).await?;
    let more = rows.len() > limit;
    let kept: Vec<_> = rows.into_iter().take(limit).collect();
    let revision = if more { kept.last().map(|row| row.2).unwrap_or(0) } else { head };
    let entries: Vec<serde_json::Value> =
        kept.iter().map(|(key, value, _)| serde_json::json!({ "key": key, "value": value })).collect();
    let used = entries.len() as i64;
    Ok(Page {
        value: serde_json::json!({
            "type": "snapshot", "space": space, "epoch": epoch, "revision": revision,
            "entries": entries, "cursor": format!("{epoch}.{revision}"),
            "next": more.then(|| format!("{epoch}.{revision}.{head}")),
        }),
        used,
    })
}

/// `POST /api/experimental/space/sync`
pub(super) async fn space_sync(body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let input: SyncInput = match decode(body).await {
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
    if input.spaces.is_empty() || input.spaces.len() > 100 {
        return space_invalid("Expected between 1 and 100 spaces".into(), Some("spaces"));
    }
    let mut seen = std::collections::HashSet::new();
    for requested in &input.spaces {
        if !seen.insert(requested.space.clone()) {
            return space_invalid("Each space may appear only once".into(), Some("spaces"));
        }
        if !valid_space_name(&requested.space) {
            return space_invalid(format!("Invalid space name: {}", requested.space), Some("space"));
        }
    }
    let epoch = store.space_epoch().await?;
    let mut budget: i64 = 500;
    let mut pages = Vec::new();
    for requested in &input.spaces {
        if budget <= 0 {
            break;
        }
        let page = space_page(store, &epoch, &requested.space, requested.cursor.as_deref(), budget as usize).await?;
        budget -= page.used;
        pages.push(page.value);
    }
    json(StatusCode::OK, serde_json::json!({ "pages": pages }))
}

/// `POST /api/experimental/space/subscribe`
pub(super) async fn space_subscribe(
    body: Incoming,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        stream: String,
        spaces: Vec<SyncSpaceInput>,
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
    let mut seen = std::collections::HashSet::new();
    for requested in &input.spaces {
        if !seen.insert(requested.space.clone()) {
            return space_invalid("Each space may appear only once".into(), Some("spaces"));
        }
    }
    if !bus.has_stream(&input.stream) {
        return stream_not_found();
    }
    // Register the subscription first (TS puts the space in the stream's map
    // before catch-up, holding changes that arrive meanwhile), then send this
    // stream its catch-up directed.
    let spaces: Vec<String> = input.spaces.iter().map(|requested| requested.space.clone()).collect();
    bus.subscribe_spaces(&input.stream, &spaces);
    let epoch = store.space_epoch().await?;
    let mut budget: i64 = 500;
    let created = opencode_util::time::now_ms() as f64;
    for requested in &input.spaces {
        let position = requested.cursor.as_deref().and_then(|cursor| parse_cursor(&epoch, cursor));
        let resync = |bus: &EventBus| {
            let payload = serde_json::json!({
                "id": format!("evt_{}", opencode_api::id::ascending()),
                "created": created,
                "type": "experimental.space.resync",
                "data": { "space": requested.space },
            });
            if let Ok(text) = serde_json::to_string(&payload) {
                bus.publish_to_stream(&input.stream, text);
            }
        };
        match position {
            Some((since, None)) if budget > 0 => {
                let rows = store.space_rows_after(&requested.space, since, budget as usize + 1).await?;
                if rows.len() as i64 > budget {
                    resync(bus);
                    budget = 0;
                    continue;
                }
                budget -= rows.len() as i64;
                for (key, value, revision) in &rows {
                    let payload = match value {
                        Some(text) => serde_json::json!({
                            "id": format!("evt_{}", opencode_api::id::ascending()),
                            "created": created,
                            "type": "experimental.space.updated",
                            "data": { "space": requested.space, "key": key, "value": text, "revision": revision },
                        }),
                        None => serde_json::json!({
                            "id": format!("evt_{}", opencode_api::id::ascending()),
                            "created": created,
                            "type": "experimental.space.deleted",
                            "data": { "space": requested.space, "key": key, "revision": revision },
                        }),
                    };
                    if let Ok(text) = serde_json::to_string(&payload) {
                        bus.publish_to_stream(&input.stream, text);
                    }
                }
            }
            _ => {
                resync(bus);
                budget = 0;
            }
        }
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// `POST /api/experimental/space/unsubscribe`
pub(super) async fn space_unsubscribe(body: Incoming, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        stream: String,
        #[serde(default)]
        spaces: Vec<String>,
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
    let mut seen = std::collections::HashSet::new();
    for space in &input.spaces {
        if !seen.insert(space.clone()) {
            return space_invalid("Each space may appear only once".into(), Some("spaces"));
        }
    }
    if !bus.has_stream(&input.stream) {
        return stream_not_found();
    }
    bus.unsubscribe_spaces(&input.stream, &input.spaces);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// `POST /api/experimental/space/reset`
pub(super) async fn space_reset(store: &Store) -> error::Result<(StatusCode, Bytes)> {
    store.space_reset_epoch().await?;
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

// ---------------------------------------------------------------- rpc / pair

/// `POST /api/rpc/:rpcID/:method`: dispatch to a plugin-registered RPC
/// handler (TS `RpcHandler`): declared/system failures are `RpcError`
/// 400, internal/invalid-output are `RpcInternalError` 500.
pub(super) async fn rpc_call(
    rpc_id: &str,
    method: &str,
    body: hyper::body::Incoming,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|e| error::Error::msg(e.to_string()))?.to_bytes();
    let input: serde_json::Value = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v.get("input").cloned())
            .unwrap_or(serde_json::Value::Null)
    };
    // Ensure the location's plugins are activated so their RPCs register
    // (the in-process registry is keyed by activation, like TS).
    let _ = super::plugin::loaded_locals("").await;
    match super::pluginexec::call_rpc(rpc_id, method, input).await {
        Ok(output) => json(StatusCode::OK, serde_json::json!({ "output": output })),
        Err((ty, message, data)) => {
            if ty == "rpc.internal" || ty == "rpc.invalid_output" {
                json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    RpcInternalError {
                        tag: RpcInternalError::TAG.into(),
                        r#type: if ty == "rpc.invalid_output" {
                            RpcInternalErrorType::RpcInvalidOutput
                        } else {
                            RpcInternalErrorType::RpcInternal
                        },
                        message,
                        data,
                    },
                )
            } else {
                json(StatusCode::BAD_REQUEST, RpcError { tag: RpcError::TAG.into(), r#type: ty.into(), message, data })
            }
        }
    }
}

#[derive(Default)]
struct PairState {
    codes: HashMap<String, i64>,
}

static PAIRS: std::sync::OnceLock<Arc<Mutex<PairState>>> = std::sync::OnceLock::new();

fn pairs() -> &'static Arc<Mutex<PairState>> {
    PAIRS.get_or_init(|| Arc::new(Mutex::new(PairState::default())))
}

/// `POST /api/pair`: mint a single-use pairing code (`randomBytes(16)` base64url, 5 min TTL).
pub(super) async fn pair_create() -> error::Result<(StatusCode, Bytes)> {
    use ring::rand::{SecureRandom, SystemRandom};
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 16];
    let _ = rng.fill(&mut bytes);
    let code = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let expires_in: i64 = 300;
    pairs().lock().await.codes.insert(code.clone(), opencode_util::time::now_ms() as i64 + expires_in * 1000);
    json(StatusCode::OK, serde_json::json!({ "code": code, "expires_in": expires_in }))
}

/// `GET /auth/connect/:code` (`server.connect`): consume the code and issue a
/// session. API clients (`Accept` without `text/html`) get `{token}`; browsers
/// get a `Max-Age=34560000` session cookie + 302 to `/`, or a plain-text 401.
pub(super) async fn pair_connect(
    code: &str,
    browser: bool,
    host: Option<&str>,
    password_digest: &ring::digest::Digest,
) -> error::Result<Response<super::PreviewBody>> {
    let mut guard = pairs().lock().await;
    let now = opencode_util::time::now_ms() as i64;
    let consumed = matches!(guard.codes.remove(code), Some(expires) if expires > now);
    drop(guard);
    if !consumed {
        if browser {
            return Ok(Response::builder().header(CONTENT_TYPE, "text/plain").status(StatusCode::UNAUTHORIZED).body(
                Full::new(Bytes::from_static(
                    b"This pairing link expired or was already used. Run `opencode pair` to get a new one.",
                ))
                .boxed_unsync(),
            )?);
        }
        let (status, body) = json(
            StatusCode::UNAUTHORIZED,
            UnauthorizedError {
                tag: UnauthorizedError::TAG.into(),
                message: "Pairing link expired or already used".into(),
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    let token = super::issue_session_token(password_digest, now);
    if !browser {
        let body = Bytes::from(serde_json::to_vec(&serde_json::json!({ "token": token }))?);
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(StatusCode::OK)
            .body(Full::new(body).boxed_unsync())?);
    }
    let name = super::session_cookie_name(host);
    let cookie = format!("{name}={token}; Max-Age={}; Path=/; HttpOnly; SameSite=Lax", super::SESSION_COOKIE_SECONDS);
    Ok(Response::builder()
        .header(LOCATION, "/")
        .header(SET_COOKIE, cookie)
        .status(StatusCode::FOUND)
        .body(Full::default().boxed_unsync())?)
}
