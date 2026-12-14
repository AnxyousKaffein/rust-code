//! Experimental blob store (`server.experimental` blob routes): raw uploads
//! stored by content hash under the server temp dir, metadata in the preview
//! DB, newest-first cursor listing, and byte content with ETag/Range/304.

use base64::Engine as _;
use http_body_util::BodyExt as _;
use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    BlobAudio, BlobFile, BlobImage, BlobImageTime, BlobInfo, BlobNotFoundError, BlobSize, BlobVideo, ConflictError,
    InvalidCursorError, InvalidRequestError, ServiceUnavailableError, TaggedError,
};
use opencode_util::error;
use opencode_util::time::now_ms;
use ring::digest::{SHA256, digest};
use serde::Deserialize;

use super::session_store::{BlobRow, Store};
use super::{json, missing};

fn blob_dir() -> std::path::PathBuf {
    opencode_local::paths::temp().join("opencode").join("blob")
}

fn blob_file(hash: &str) -> std::path::PathBuf {
    blob_dir().join(hash)
}

pub(super) fn blob_file_pub(hash: &str) -> std::path::PathBuf {
    blob_file(hash)
}

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        BlobNotFoundError {
            tag: BlobNotFoundError::TAG.into(),
            blob_id: id.to_owned(),
            message: format!("Blob not found: {id}"),
        },
    )
}

fn is_valid_blob_id(id: &str) -> bool {
    // ^blob_[0-9a-f]{12}[0-9A-Za-z]{14}$
    let Some(rest) = id.strip_prefix("blob_") else { return false };
    rest.len() == 26
        && rest[..12].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        && rest[12..].chars().all(|c| c.is_ascii_alphanumeric())
}

fn invalid_id() -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: "Expected a Blob.ID\n  at [\"blobID\"]".into(),
            kind: Some("Params".into()),
            field: None,
        },
    )
}

pub(super) fn to_info_pub(row: &BlobRow) -> serde_json::Value {
    serde_json::to_value(to_info(row)).unwrap_or(serde_json::Value::Null)
}

fn to_info(row: &BlobRow) -> BlobInfo {
    let time = BlobImageTime { created: row.time_created, updated: row.time_updated };
    let base_session = row.session_id.clone().map(Into::into);
    let metadata =
        row.metadata.as_deref().and_then(|text| serde_json::from_str::<opencode_api_types::BlobMetadata>(text).ok());
    let size = match (row.width, row.height) {
        (Some(width), Some(height)) => Some(BlobSize { width: width as f64, height: height as f64 }),
        (Some(width), None) => Some(BlobSize { width: width as f64, height: 0.0 }),
        (None, Some(height)) => Some(BlobSize { width: 0.0, height: height as f64 }),
        (None, None) => None,
    };
    if row.mime.starts_with("image/") {
        BlobInfo::Image(BlobImage {
            r#type: Default::default(),
            id: row.id.clone().into(),
            session_id: base_session,
            mime: row.mime.clone(),
            bytes: row.bytes as f64,
            name: row.name.clone(),
            metadata,
            time,
            size,
        })
    } else if row.mime.starts_with("video/") {
        BlobInfo::Video(BlobVideo {
            r#type: Default::default(),
            id: row.id.clone().into(),
            session_id: base_session,
            mime: row.mime.clone(),
            bytes: row.bytes as f64,
            name: row.name.clone(),
            metadata,
            time,
            size,
            duration_ms: row.duration_ms.map(|value| value as f64),
        })
    } else if row.mime.starts_with("audio/") {
        BlobInfo::Audio(BlobAudio {
            r#type: Default::default(),
            id: row.id.clone().into(),
            session_id: base_session,
            mime: row.mime.clone(),
            bytes: row.bytes as f64,
            name: row.name.clone(),
            metadata,
            time,
            duration_ms: row.duration_ms.map(|value| value as f64),
        })
    } else {
        BlobInfo::File(BlobFile {
            r#type: Default::default(),
            id: row.id.clone().into(),
            session_id: base_session,
            mime: row.mime.clone(),
            bytes: row.bytes as f64,
            name: row.name.clone(),
            metadata,
            time,
        })
    }
}

struct Anchor {
    session_id: Option<String>,
    mime: Option<String>,
    time: f64,
    id: String,
    direction: String,
}

fn encode_cursor(anchor: &Anchor) -> String {
    let mut object = serde_json::Map::new();
    if let Some(session_id) = &anchor.session_id {
        object.insert("sessionID".into(), serde_json::Value::String(session_id.clone()));
    }
    if let Some(mime) = &anchor.mime {
        object.insert("mime".into(), serde_json::Value::String(mime.clone()));
    }
    object.insert("time".into(), serde_json::json!(anchor.time));
    object.insert("id".into(), serde_json::Value::String(anchor.id.clone()));
    object.insert("direction".into(), serde_json::Value::String(anchor.direction.clone()));
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::Value::Object(object).to_string().as_bytes())
}

fn decode_cursor(raw: &str) -> Option<Anchor> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw.as_bytes()).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let time = value.get("time")?.as_f64()?;
    let id = value.get("id")?.as_str()?.to_owned();
    let direction = value.get("direction")?.as_str()?.to_owned();
    if direction != "previous" && direction != "next" {
        return None;
    }
    Some(Anchor {
        session_id: value.get("sessionID").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        mime: value.get("mime").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        time,
        id,
        direction,
    })
}

fn query_params(query: Option<&str>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.unwrap_or("").as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

/// `GET /api/experimental/blob`
pub(super) async fn list(query: Option<&str>, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let params = query_params(query);
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let limit = match get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(0) | Err(_) => {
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
            Ok(value) => value,
        },
        None => 50,
    };
    let anchor = match get("cursor") {
        Some(raw) => match decode_cursor(&raw) {
            Some(anchor) => Some(anchor),
            None => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidCursorError { tag: InvalidCursorError::TAG.into(), message: "Invalid cursor".into() },
                );
            }
        },
        None => None,
    };
    let session_id = match &anchor {
        Some(anchor) => anchor.session_id.clone(),
        None => get("sessionID"),
    };
    let mime = match &anchor {
        Some(anchor) => anchor.mime.clone(),
        None => get("mime"),
    };
    let rows = store
        .blob_list(
            session_id.as_deref(),
            mime.as_deref(),
            limit,
            anchor.as_ref().map(|a| (a.id.as_str(), a.time, a.direction.as_str())),
        )
        .await?;
    let data: Vec<BlobInfo> = rows.iter().map(to_info).collect();
    let make = |row: &BlobRow, direction: &str| -> String {
        encode_cursor(&Anchor {
            session_id: session_id.clone(),
            mime: mime.clone(),
            time: row.time_created,
            id: row.id.clone(),
            direction: direction.to_owned(),
        })
    };
    let previous = rows.first().map(|row| make(row, "previous"));
    let next = rows.last().map(|row| make(row, "next"));
    json(
        StatusCode::OK,
        serde_json::json!({
            "data": data,
            "cursor": {
                "previous": previous,
                "next": next,
            }
        }),
    )
}

/// `POST /api/experimental/blob`: store the raw body by content hash.
pub(super) async fn create(
    query: Option<&str>,
    body: Incoming,
    content_type: Option<String>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let params = query_params(query);
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let name = get("name");
    let session_id = get("sessionID");
    if let Some(session_id) = &session_id
        && !session_id.starts_with("ses")
    {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected a string starting with \"ses\"\n  at [\"sessionID\"]".into(),
                kind: Some("Query".into()),
                field: None,
            },
        );
    }
    if let Some(session_id) = &session_id
        && store.get(session_id).await?.is_none()
    {
        return json(
            StatusCode::NOT_FOUND,
            opencode_api_types::SessionNotFoundError {
                tag: opencode_api_types::SessionNotFoundError::TAG.into(),
                session_id: session_id.clone(),
                message: format!("Session not found: {session_id}"),
            },
        );
    }
    let data = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "The upload ended before its body was complete".into(),
                    kind: None,
                    field: None,
                },
            );
        }
    };
    let hash = hex_lower(digest(&SHA256, &data).as_ref());
    let dir = blob_dir();
    if let Err(error) = tokio::fs::create_dir_all(&dir).await {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("Could not store blob: {error}"),
                service: Some("blob".into()),
            },
        );
    }
    if let Err(error) = tokio::fs::write(blob_file(&hash), &data).await {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("Could not store blob: {error}"),
                service: Some("blob".into()),
            },
        );
    }
    let head_len = data.len().min(64);
    let mime = opencode_ai::detect_media_type(&data[..head_len])
        .map(ToOwned::to_owned)
        .or_else(|| {
            content_type.clone().and_then(|value| {
                value.split(';').next().map(str::trim).filter(|v| !v.is_empty()).map(ToOwned::to_owned)
            })
        })
        .unwrap_or_else(|| "application/octet-stream".to_owned());
    // Image dimensions are read in a follow-up in TS; the preview leaves them
    // unset (size/duration heads-up is a later slice).
    let id = format!("blob_{}", opencode_api::id::descending());
    let now = now_ms() as f64;
    let row = BlobRow {
        id: id.clone(),
        session_id: session_id.clone(),
        hash: hash.clone(),
        mime,
        bytes: data.len() as u64,
        name,
        width: None,
        height: None,
        duration_ms: None,
        metadata: None,
        time_created: now,
        time_updated: now,
    };
    store.blob_insert(&row).await?;
    json(StatusCode::OK, serde_json::json!({ "data": to_info(&row) }))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `GET /api/experimental/blob/:blobID`
pub(super) async fn get(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if !is_valid_blob_id(id) {
        return invalid_id();
    }
    match store.blob_get(id).await? {
        Some(row) => json(StatusCode::OK, serde_json::json!({ "data": to_info(&row) })),
        None => not_found(id),
    }
}

/// `GET /api/experimental/blob/:blobID/content` with ETag/Range/304.
pub(super) async fn content(id: &str, headers: &hyper::HeaderMap, store: &Store) -> error::Result<super::fs::Response> {
    if !is_valid_blob_id(id) {
        let (status, body) = invalid_id()?;
        return Ok(super::fs::Response::Json(status, body));
    }
    let Some(row) = store.blob_get(id).await? else {
        let (status, body) = not_found(id)?;
        return Ok(super::fs::Response::Json(status, body));
    };
    let etag = format!("\"{id}\"");
    let download: Vec<(String, String)> = vec![
        ("cache-control".into(), "private, max-age=31536000, immutable".into()),
        ("etag".into(), etag.clone()),
        ("accept-ranges".into(), "bytes".into()),
        ("content-security-policy".into(), super::fs::CONTENT_SECURITY_POLICY.to_owned()),
        ("referrer-policy".into(), "no-referrer".into()),
        ("x-content-type-options".into(), "nosniff".into()),
    ];
    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());
    if let Some(value) = if_none_match
        && value.split(',').any(|tag| tag.trim() == "*" || tag.trim().strip_prefix("W/").unwrap_or(tag.trim()) == etag)
    {
        return Ok(super::fs::Response::Prebuilt {
            status: StatusCode::NOT_MODIFIED,
            headers: download,
            body: Bytes::new(),
        });
    }
    let range_header = headers.get("range").and_then(|v| v.to_str().ok()).map(ToOwned::to_owned);
    let if_range = headers.get("if-range").and_then(|v| v.to_str().ok()).map(|v| v.trim().to_owned());
    let range = match (&range_header, &if_range) {
        (Some(value), None) => parse_blob_range(value, row.bytes),
        (Some(value), Some(expected)) if expected == &etag => parse_blob_range(value, row.bytes),
        _ => BlobRange::None,
    };
    let path = blob_file(&row.hash);
    match range {
        BlobRange::Unsatisfiable => {
            let mut hdrs = download.clone();
            hdrs.push(("content-range".into(), format!("bytes */{}", row.bytes)));
            Ok(super::fs::Response::Prebuilt {
                status: StatusCode::RANGE_NOT_SATISFIABLE,
                headers: hdrs,
                body: Bytes::new(),
            })
        }
        BlobRange::Single { start, end } => {
            let bytes = read_blob_slice(&path, start, end - start + 1).await;
            let mut hdrs = download.clone();
            hdrs.push(("content-range".into(), format!("bytes {start}-{end}/{}", row.bytes)));
            hdrs.push(("content-length".into(), (end - start + 1).to_string()));
            hdrs.push(("content-type".into(), row.mime.clone()));
            Ok(super::fs::Response::Prebuilt { status: StatusCode::PARTIAL_CONTENT, headers: hdrs, body: bytes })
        }
        BlobRange::None => {
            let bytes = match tokio::fs::read(&path).await {
                Ok(bytes) => Bytes::from(bytes),
                Err(error) if missing(&error) => {
                    let (status, body) = not_found(id)?;
                    return Ok(super::fs::Response::Json(status, body));
                }
                Err(error) => return Err(error.into()),
            };
            let mut hdrs = download.clone();
            hdrs.push(("content-type".into(), row.mime.clone()));
            hdrs.push(("content-length".into(), row.bytes.to_string()));
            Ok(super::fs::Response::Prebuilt { status: StatusCode::OK, headers: hdrs, body: bytes })
        }
    }
}

enum BlobRange {
    None,
    Unsatisfiable,
    Single { start: u64, end: u64 },
}

fn parse_blob_range(header: &str, size: u64) -> BlobRange {
    let lowered = header.trim().to_ascii_lowercase();
    let Some(rest) = lowered.strip_prefix("bytes=").map(str::trim) else { return BlobRange::None };
    let Some((left, right)) = rest.split_once('-') else { return BlobRange::None };
    let (left, right) = (left.trim(), right.trim());
    if left.is_empty() && right.is_empty() {
        return BlobRange::None;
    }
    if left.is_empty() {
        let Ok(suffix) = right.parse::<u64>() else { return BlobRange::None };
        if suffix == 0 || size == 0 {
            return BlobRange::Unsatisfiable;
        }
        return BlobRange::Single { start: size.saturating_sub(suffix), end: size - 1 };
    }
    let Ok(start) = left.parse::<u64>() else { return BlobRange::None };
    let end = if right.is_empty() {
        size.saturating_sub(1)
    } else {
        match right.parse::<u64>() {
            Ok(value) => value,
            Err(_) => return BlobRange::None,
        }
    };
    if start > end || start >= size {
        return BlobRange::Unsatisfiable;
    }
    BlobRange::Single { start, end: end.min(size - 1) }
}

async fn read_blob_slice(path: &std::path::Path, start: u64, length: u64) -> Bytes {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(path).await else { return Bytes::new() };
    if file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return Bytes::new();
    }
    let mut buffer = vec![0u8; length.min(64 * 1024 * 1024) as usize];
    match file.read(&mut buffer).await {
        Ok(read) => {
            buffer.truncate(read);
            Bytes::from(buffer)
        }
        Err(_) => Bytes::new(),
    }
}

/// `GET /api/experimental/media/:hash`: content-addressed blob by SHA-256,
/// only when a stored message or inbox item still references it.
pub(super) async fn media_get(
    hash: &str,
    headers: &hyper::HeaderMap,
    store: &Store,
) -> error::Result<super::fs::Response> {
    let path = format!("/api/experimental/media/{hash}");
    let missing_media = |hash: &str| {
        json(
            StatusCode::NOT_FOUND,
            opencode_api_types::FileNotFoundError {
                tag: opencode_api_types::FileNotFoundError::TAG.into(),
                path: path.clone(),
                message: format!("Media blob not found: {hash}"),
            },
        )
    };
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        let (status, body) = json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected a string matching the RegExp ^[0-9a-f]{64}$\n  at [\"hash\"]".into(),
                kind: Some("Params".into()),
                field: None,
            },
        )?;
        return Ok(super::fs::Response::Json(status, body));
    }
    if !store.hash_referenced(hash).await? {
        let (status, body) = missing_media(hash)?;
        return Ok(super::fs::Response::Json(status, body));
    }
    let Some(row) = store.blob_by_hash(hash).await? else {
        let (status, body) = missing_media(hash)?;
        return Ok(super::fs::Response::Json(status, body));
    };
    let etag = format!("\"{hash}\"");
    let inline = matches!(row.mime.as_str(), "image/png" | "image/jpeg" | "image/gif" | "image/webp");
    let mut hdrs: Vec<(String, String)> = vec![
        ("cache-control".into(), "private, max-age=31536000, immutable".into()),
        ("etag".into(), etag.clone()),
        ("content-disposition".into(), "attachment".into()),
        ("content-security-policy".into(), super::fs::CONTENT_SECURITY_POLICY.to_owned()),
        ("referrer-policy".into(), "no-referrer".into()),
        ("x-content-type-options".into(), "nosniff".into()),
        ("content-type".into(), if inline { row.mime.clone() } else { "application/octet-stream".to_owned() }),
    ];
    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());
    if let Some(value) = if_none_match
        && value.split(',').any(|tag| tag.trim() == "*" || tag.trim().strip_prefix("W/").unwrap_or(tag.trim()) == etag)
    {
        return Ok(super::fs::Response::Prebuilt {
            status: StatusCode::NOT_MODIFIED,
            headers: hdrs,
            body: Bytes::new(),
        });
    }
    let bytes = match tokio::fs::read(blob_file(&row.hash)).await {
        Ok(bytes) => Bytes::from(bytes),
        Err(_) => {
            let (status, body) = missing_media(hash)?;
            return Ok(super::fs::Response::Json(status, body));
        }
    };
    hdrs.push(("content-length".into(), row.bytes.to_string()));
    Ok(super::fs::Response::Prebuilt { status: StatusCode::OK, headers: hdrs, body: bytes })
}

/// `PATCH /api/experimental/blob/:blobID`
pub(super) async fn update(id: &str, body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if !is_valid_blob_id(id) {
        return invalid_id();
    }
    #[derive(Deserialize)]
    struct Patch {
        #[serde(default, deserialize_with = "present")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        metadata: Option<Option<serde_json::Value>>,
    }
    fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return Err(error.into()),
    };
    let patch: Patch = match serde_json::from_slice(&bytes) {
        Ok(patch) => patch,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    if let Some(Some(metadata)) = &patch.metadata {
        let rendered = serde_json::to_string(metadata).unwrap_or_default();
        if rendered.len() > 100 * 1024 {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "metadata must be at most 102400 bytes as JSON".into(),
                    kind: None,
                    field: Some("metadata".into()),
                },
            );
        }
    }
    let metadata_text = patch
        .metadata
        .as_ref()
        .map(|value| value.as_ref().map(|inner| serde_json::to_string(inner).unwrap_or_else(|_| "null".into())));
    match store.blob_update(id, patch.name.clone(), metadata_text).await? {
        Some(row) => json(StatusCode::OK, serde_json::json!({ "data": to_info(&row) })),
        None => not_found(id),
    }
}

/// `DELETE /api/experimental/blob/:blobID`
pub(super) async fn remove(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if !is_valid_blob_id(id) {
        return invalid_id();
    }
    match store.blob_remove(id).await? {
        Some(hash) => {
            if !store.blob_hash_shared(&hash).await? {
                let _ = tokio::fs::remove_file(blob_file(&hash)).await;
            }
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        None => json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("Blob {id} is still referenced by a session"),
                resource: Some(id.to_owned()),
            },
        ),
    }
}
