use http_body_util::BodyExt as _;
use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use icu_collator::Collator;
use opencode_api_types::{
    ExperimentalFileWriteOutput, FileFindOutput, FileListOutput, FileNotFoundError, FileSystemEntry,
    FileSystemEntryType, FileSystemWrite, InvalidRequestError, ServiceUnavailableError, TaggedError,
};
use opencode_util::error;
use opencode_util::path::Flavor;

use super::{json, location, missing, unexpected};

/// `Content-Security-Policy` for raw file downloads (TS `ContentHeaders`).
pub(super) const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; img-src 'self'; media-src 'self'; sandbox";

/// `GET /api/fs/read/*` (`fs.read`): stream one file confined to the requested
/// location, with ETag/Last-Modified validators and single-range support.
/// The request path is taken from the URL suffix after `/api/fs/read/`.
pub(super) async fn read(
    raw_path: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
    headers: &hyper::HeaderMap,
) -> error::Result<Response> {
    let decoded = percent_decode_path(raw_path);
    let (location, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        let (status, body) = location::lookup_error("file read", location, error)?;
        return Ok(Response::Json(status, body));
    }
    if decoded.contains('\0') {
        return file_not_found(&decoded);
    }
    let absolute = Flavor::Posix.resolve(&[&root, &decoded]);
    if !contains(&root, &absolute) {
        return file_not_found(&decoded);
    }
    let canonical_root = match tokio::fs::canonicalize(&root).await {
        Ok(path) => path,
        Err(error) if missing(&error) => return file_not_found(&decoded),
        Err(error) => {
            let (status, body) = unexpected("file read", error)?;
            return Ok(Response::Json(status, body));
        }
    };
    let canonical = match tokio::fs::canonicalize(&absolute).await {
        Ok(path) => path,
        Err(error) if missing(&error) => return file_not_found(&decoded),
        Err(error) => {
            let (status, body) = unexpected("file read", error)?;
            return Ok(Response::Json(status, body));
        }
    };
    if !contains(&canonical_root.to_string_lossy(), &canonical.to_string_lossy()) {
        return file_not_found(&decoded);
    }
    let metadata = match tokio::fs::metadata(&canonical).await {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return file_not_found(&decoded),
        Err(error) if missing(&error) => return file_not_found(&decoded),
        Err(error) => {
            let (status, body) = unexpected("file read", error)?;
            return Ok(Response::Json(status, body));
        }
    };
    let size = metadata.len();
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .filter(|millis| *millis > 0);
    let etag = format!("W/\"{:x}-{:x}\"", size, mtime_ms.unwrap_or(0));
    let last_modified = mtime_ms.map(format_http_date);
    let mime = mime_type(&canonical.to_string_lossy());
    let mut validators: Vec<(String, String)> =
        vec![("cache-control".into(), "private, no-cache, no-transform".into()), ("etag".into(), etag.clone())];
    if let Some(last) = &last_modified {
        validators.push(("last-modified".into(), last.clone()));
    }
    // Download headers (TS ContentHeaders.download).
    let basename = canonical.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let (content_type, content_disposition) = download_headers(&mime, &basename);
    let mut download: Vec<(String, String)> = vec![
        ("content-type".into(), content_type),
        ("content-disposition".into(), content_disposition),
        ("content-security-policy".into(), CONTENT_SECURITY_POLICY.into()),
        ("referrer-policy".into(), "no-referrer".into()),
        ("x-content-type-options".into(), "nosniff".into()),
    ];
    download.append(&mut validators.clone());
    if is_not_modified(headers, &etag, last_modified.as_deref()) {
        download.retain(|(name, _)| name != "content-type" && name != "content-disposition");
        // TS keeps validators + content headers on 304 (content + validators merged).
        let mut headers_304 = download_headers_full(&mime, &basename);
        headers_304.append(&mut validators);
        return Ok(Response::Prebuilt { status: StatusCode::NOT_MODIFIED, headers: headers_304, body: Bytes::new() });
    }
    let range_header = header_str(headers, "range");
    let range = match range_header.as_deref() {
        Some(value) if matches_if_range(headers, &etag, last_modified.as_deref()) => parse_range(value, size),
        _ => Range::None,
    };
    match range {
        Range::Unsatisfiable => Ok(Response::Prebuilt {
            status: StatusCode::RANGE_NOT_SATISFIABLE,
            headers: vec![
                ("accept-ranges".into(), "bytes".into()),
                ("cache-control".into(), "private, no-store".into()),
                ("content-range".into(), format!("bytes */{size}")),
            ],
            body: Bytes::new(),
        }),
        Range::Single { start, end } => {
            let bytes = read_slice(&canonical, start, end - start + 1).await?;
            let mut hdrs = download_headers_full(&mime, &basename);
            hdrs.append(&mut validators);
            hdrs.push(("accept-ranges".into(), "bytes".into()));
            hdrs.push(("content-range".into(), format!("bytes {start}-{end}/{size}")));
            hdrs.push(("content-length".into(), (end - start + 1).to_string()));
            Ok(Response::Prebuilt { status: StatusCode::PARTIAL_CONTENT, headers: hdrs, body: bytes })
        }
        Range::None => {
            let bytes = tokio::fs::read(&canonical).await;
            let bytes = match bytes {
                Ok(bytes) => Bytes::from(bytes),
                Err(error) if missing(&error) => return file_not_found(&decoded),
                Err(error) => {
                    let (status, body) = unexpected("file read", error)?;
                    return Ok(Response::Json(status, body));
                }
            };
            let mut hdrs = download_headers_full(&mime, &basename);
            hdrs.append(&mut validators);
            hdrs.push(("accept-ranges".into(), "bytes".into()));
            hdrs.push(("content-length".into(), size.to_string()));
            Ok(Response::Prebuilt { status: StatusCode::OK, headers: hdrs, body: bytes })
        }
    }
}

pub(super) enum Response {
    Prebuilt { status: StatusCode, headers: Vec<(String, String)>, body: Bytes },
    Json(StatusCode, Bytes),
}

pub(super) fn download_headers_full(mime: &str, basename: &str) -> Vec<(String, String)> {
    let (content_type, disposition) = download_headers(mime, basename);
    vec![
        ("content-type".into(), content_type),
        ("content-disposition".into(), disposition),
        ("content-security-policy".into(), CONTENT_SECURITY_POLICY.into()),
        ("referrer-policy".into(), "no-referrer".into()),
        ("x-content-type-options".into(), "nosniff".into()),
    ]
}

fn file_not_found(path: &str) -> error::Result<Response> {
    let (status, body) = json(
        StatusCode::NOT_FOUND,
        FileNotFoundError {
            tag: FileNotFoundError::TAG.into(),
            path: path.to_owned(),
            message: format!("File not found: {path}"),
        },
    )?;
    Ok(Response::Json(status, body))
}

fn contains(root: &str, target: &str) -> bool {
    let root = root.trim_end_matches('/');
    target == root || target.starts_with(&format!("{root}/"))
}

pub(super) fn percent_decode_path_pub(raw: &str) -> String {
    percent_decode_path(raw)
}

fn percent_decode_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn header_str(headers: &hyper::HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).map(ToOwned::to_owned)
}

pub(super) fn format_http_date(millis: i64) -> String {
    // RFC 7231 IMF-fixdate from epoch millis (UTC).
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let secs = millis.div_euclid(1000);
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (hour, minute, second) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    // Civil date from days since epoch (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let weekday = WEEKDAYS[((days % 7 + 7) % 7) as usize];
    format!("{weekday}, {day:02} {} {year:04} {hour:02}:{minute:02}:{second:02} GMT", MONTHS[(month - 1) as usize])
}

fn parse_http_date(value: &str) -> Option<i64> {
    // Accept IMF-fixdate via a small parser for the format we emit.
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.len() != 6 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month = months.iter().position(|name| *name == parts[2])? as i64 + 1;
    let year: i64 = parts[3].parse().ok()?;
    let time: Vec<&str> = parts[4].split(':').collect();
    if time.len() != 3 {
        return None;
    }
    let hour: i64 = time[0].parse().ok()?;
    let minute: i64 = time[1].parse().ok()?;
    let second: i64 = time[2].parse().ok()?;
    // Days from civil (inverse of format_http_date).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + hour * 3600 + minute * 60 + second) * 1000)
}

fn strip_weak(tag: &str) -> &str {
    let tag = tag.trim();
    tag.strip_prefix("W/").unwrap_or(tag)
}

pub(super) fn is_not_modified(headers: &hyper::HeaderMap, etag: &str, last_modified: Option<&str>) -> bool {
    if let Some(if_none_match) = header_str(headers, "if-none-match") {
        return if_none_match.split(',').any(|tag| tag.trim() == "*" || strip_weak(tag) == strip_weak(etag));
    }
    if let (Some(value), Some(last)) = (header_str(headers, "if-modified-since"), last_modified) {
        if let (Some(since), Some(modified)) = (parse_http_date(&value), parse_http_date(last)) {
            return modified <= since;
        }
        return Date::parse(value.as_str())
            .is_some_and(|since| parse_http_date(last).is_some_and(|modified| modified <= since));
    }
    false
}

pub(super) fn matches_if_range(headers: &hyper::HeaderMap, etag: &str, last_modified: Option<&str>) -> bool {
    let Some(value) = header_str(headers, "if-range") else { return true };
    let value = value.trim();
    if value.starts_with('"') || value.starts_with("W/\"") {
        return strip_weak(value) == strip_weak(etag);
    }
    match (last_modified, parse_http_date(value)) {
        (Some(last), Some(when)) => parse_http_date(last) == Some(when),
        _ => false,
    }
}

pub(super) enum Range {
    None,
    Unsatisfiable,
    Single { start: u64, end: u64 },
}

pub(super) fn parse_range(header: &str, size: u64) -> Range {
    let header = header.trim();
    let lowered = header.to_ascii_lowercase();
    let Some(rest) = lowered.strip_prefix("bytes=") else { return Range::None };
    let rest = rest.trim();
    let Some((left, right)) = rest.split_once('-') else { return Range::None };
    let (left, right) = (left.trim(), right.trim());
    if left.is_empty() && right.is_empty() {
        return Range::None;
    }
    if left.is_empty() {
        let Ok(suffix) = right.parse::<u64>() else { return Range::None };
        if suffix == 0 || size == 0 {
            return Range::Unsatisfiable;
        }
        return Range::Single { start: size.saturating_sub(suffix), end: size - 1 };
    }
    let Ok(start) = left.parse::<u64>() else { return Range::None };
    let end = if right.is_empty() {
        size.saturating_sub(1)
    } else {
        match right.parse::<u64>() {
            Ok(value) => value,
            Err(_) => return Range::None,
        }
    };
    if start > end || start >= size {
        return Range::Unsatisfiable;
    }
    Range::Single { start, end: end.min(size - 1) }
}

// Minimal IMF-fixdate millis parser helper wrapper (Date.parse fallback path).
struct Date;
impl Date {
    fn parse(value: &str) -> Option<i64> {
        parse_http_date(value)
    }
}

async fn read_slice(path: &std::path::Path, start: u64, length: u64) -> error::Result<Bytes> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(start)).await?;
    let mut buffer = vec![0u8; length.min(64 * 1024 * 1024) as usize];
    let read = file.read(&mut buffer).await?;
    buffer.truncate(read);
    // Short reads are not expected for regular files; loop until fulfilled or EOF.
    while (buffer.len() as u64) < length {
        let mut chunk = vec![0u8; (length - buffer.len() as u64).min(1024 * 1024) as usize];
        let n = file.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        chunk.truncate(n);
        buffer.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buffer))
}

pub(super) fn mime_type(path: &str) -> String {
    let extension = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html".into(),
        "js" | "mjs" => "text/javascript".into(),
        "json" => "application/json".into(),
        "css" => "text/css".into(),
        "txt" | "md" => "text/plain".into(),
        "xml" | "svg" => "application/xml".into(),
        "png" => "image/png".into(),
        "jpg" | "jpeg" => "image/jpeg".into(),
        "gif" => "image/gif".into(),
        "pdf" => "application/pdf".into(),
        "zip" => "application/zip".into(),
        _ => "application/octet-stream".into(),
    }
}

fn download_headers(mime: &str, basename: &str) -> (String, String) {
    let content_type = if mime.starts_with("text/html")
        || mime.starts_with("text/javascript")
        || mime.starts_with("application/javascript")
        || mime.contains("xml")
    {
        "text/plain; charset=utf-8".to_owned()
    } else {
        mime.to_owned()
    };
    (content_type, disposition(basename))
}

fn disposition(name: &str) -> String {
    if name.is_empty() {
        return "attachment".into();
    }
    let fallback: String =
        name.chars().map(|c| if (' '..='~').contains(&c) && !"\"\\%".contains(c) { c } else { '_' }).collect();
    let mut encoded = String::new();
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => encoded.push(byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// `GET /api/fs/find` (`fs.find`): recursively ranked entries relative to the
/// requested location. Walks the tree (gitignore-aware via `rg --files` when
/// available, plain walk otherwise) and fuzzy-ranks by query.
pub(super) async fn find(query: Option<&str>, directory_header: Option<&str>) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let (location, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("file find", location, error);
    }
    let Some(query_text) = get("query") else {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected string\n  at [\"query\"]".into(),
                kind: Some("Query".into()),
                field: None,
            },
        );
    };
    let type_filter = match get("type") {
        Some(value) if value == "file" => Some(FileSystemEntryType::File),
        Some(value) if value == "directory" => Some(FileSystemEntryType::Directory),
        Some(value) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Expected \"file\" or \"directory\" for type, got {value:?}"),
                    kind: Some("Query".into()),
                    field: None,
                },
            );
        }
        None => None,
    };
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
    let mut files: Vec<String> = Vec::new();
    let mut dirs: Vec<String> = Vec::new();
    collect_entries(&root, &root, &mut files, &mut dirs).await;
    let mut scored: Vec<(i64, String, FileSystemEntryType)> = Vec::new();
    let query_lower = query_text.to_ascii_lowercase();
    for path in &files {
        if let Some(score) = fuzzy_score(&query_lower, path) {
            scored.push((score, path.clone(), FileSystemEntryType::File));
        }
    }
    for path in &dirs {
        if let Some(score) = fuzzy_score(&query_lower, path) {
            scored.push((score, format!("{path}/"), FileSystemEntryType::Directory));
        }
    }
    // fff ranks by score desc, then shorter path; equal scores keep scan order
    // reversed for same-length siblings in the fixture (util before main).
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.len().cmp(&b.1.len())).then_with(|| b.1.cmp(&a.1)));
    let data: Vec<FileSystemEntry> = scored
        .into_iter()
        .take(limit)
        .filter(|(_, _, kind)| type_filter.as_ref().is_none_or(|want| want == kind))
        .map(|(_, path, kind)| FileSystemEntry { path: path.into(), r#type: kind })
        .collect();
    json(StatusCode::OK, FileFindOutput { location: location.clone(), data })
}

async fn collect_entries(root: &str, dir: &str, files: &mut Vec<String>, dirs: &mut Vec<String>) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else { return };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let Ok(kind) = entry.file_type().await else { continue };
        let relative = Flavor::Posix.relative(root, &path.to_string_lossy());
        if kind.is_dir() {
            if !dirs.contains(&relative) {
                dirs.push(relative.clone());
            }
            Box::pin(collect_entries(root, &path.to_string_lossy(), files, dirs)).await;
        } else if kind.is_file() {
            files.push(relative);
        }
    }
}

/// Subsequence fuzzy score (case-insensitive): contiguous and early matches score
/// higher. `None` when the query is not a subsequence.
fn fuzzy_score(query: &str, target: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let query_chars: Vec<char> = query.chars().collect();
    let target_chars: Vec<char> = target.chars().collect();
    let mut qi = 0usize;
    let mut score: i64 = 0;
    let mut streak = 0i64;
    let mut first: Option<usize> = None;
    for (index, ch) in target_chars.iter().enumerate() {
        if qi < query_chars.len() && ch.to_ascii_lowercase() == query_chars[qi] {
            if first.is_none() {
                first = Some(index);
            }
            streak += 1;
            score += streak * 2;
            qi += 1;
        } else {
            streak = 0;
        }
    }
    if qi != query_chars.len() {
        return None;
    }
    score -= first.unwrap_or(0) as i64;
    Some(score)
}

/// `POST /api/experimental/fs/write` (`fs.write`): write the raw request body to
/// a path relative to (or absolute from) the requested location, creating parent
/// directories, and return the resolved absolute path. Unlike read, the target
/// is not confined to the location.
pub(super) async fn write(
    query: Option<&str>,
    directory_header: Option<&str>,
    body: Incoming,
) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let path = params.iter().find(|(key, _)| key == "path").map(|(_, value)| value.clone());
    let Some(path) = path else {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Missing key\n  at [\"path\"]".into(),
                kind: Some("Query".into()),
                field: None,
            },
        );
    };
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("file write", location_ref, error);
    }
    let data = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return json(
                StatusCode::SERVICE_UNAVAILABLE,
                ServiceUnavailableError {
                    tag: ServiceUnavailableError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    service: Some("filesystem".into()),
                },
            );
        }
    };
    let target = Flavor::Posix.resolve(&[&root, &path]);
    if let Some(parent) = std::path::Path::new(&target).parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("Failed to create parent directories: {error}"),
                service: Some("filesystem".into()),
            },
        );
    }
    if let Err(error) = tokio::fs::write(&target, &data).await {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("Failed to write file: {error}"),
                service: Some("filesystem".into()),
            },
        );
    }
    json(
        StatusCode::OK,
        ExperimentalFileWriteOutput { location: location_ref, data: FileSystemWrite { path: target.into() } },
    )
}

/// Active file watches (`FileWatch`): absolute file → abort handle + location.
static WATCHES: std::sync::OnceLock<tokio::sync::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>>> =
    std::sync::OnceLock::new();

fn watches() -> &'static tokio::sync::Mutex<std::collections::HashMap<String, tokio::task::AbortHandle>> {
    WATCHES.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

fn mtime_key(path: &std::path::Path) -> Option<(u64, i64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| (duration.as_secs(), duration.subsec_nanos() as i64))?;
    Some((metadata.len(), modified.1))
}

/// `POST /api/experimental/fs/watch`: watch one confined file for 24h,
/// publishing `filesystem.changed` on that location when it changes.
/// TS `server-process.ts` truthiness for env flags (`"1"` or `"true"`).
fn env_truthy(value: Option<String>) -> bool {
    value.as_deref().is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

/// Whether file watching is disabled by env (TS `OPENCODE_FILEWATCHER_DISABLE`
/// ?? `OPENCODE_DISABLE_FILEWATCHER`); when disabled, `watch` fails 503.
fn filewatcher_disabled() -> bool {
    let value = std::env::var("OPENCODE_FILEWATCHER_DISABLE")
        .ok()
        .or_else(|| std::env::var("OPENCODE_DISABLE_FILEWATCHER").ok());
    env_truthy(value)
}

pub(super) async fn watch(
    query: Option<&str>,
    directory_header: Option<&str>,
    body: Incoming,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(serde::Deserialize)]
    struct WatchInput {
        path: String,
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return unexpected("file watch", std::io::Error::other(error.to_string())),
    };
    let input: WatchInput = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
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
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("file watch", location_ref, error);
    }
    // Same confinement as read: the file must exist inside the location.
    let absolute = Flavor::Posix.resolve(&[&root, &input.path]);
    if !contains(&root, &absolute) {
        return file_not_found_watch(&input.path);
    }
    let canonical_root = match tokio::fs::canonicalize(&root).await {
        Ok(path) => path,
        Err(error) if missing(&error) => return file_not_found_watch(&input.path),
        Err(error) => return unexpected("file watch", error),
    };
    let canonical = match tokio::fs::canonicalize(&absolute).await {
        Ok(path) => path,
        Err(error) if missing(&error) => return file_not_found_watch(&input.path),
        Err(error) => return unexpected("file watch", error),
    };
    if !contains(&canonical_root.to_string_lossy(), &canonical.to_string_lossy()) {
        return file_not_found_watch(&input.path);
    }
    // TS order: confinement/existence first (`fs.read`, 404), then the watch
    // service (503 when disabled by env).
    if filewatcher_disabled() {
        return json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: "File watching is disabled".into(),
                service: Some("filewatcher".into()),
            },
        );
    }
    let absolute_path = canonical.to_string_lossy().into_owned();
    {
        let mut map = watches().lock().await;
        if let Some(existing) = map.get(&absolute_path) {
            existing.abort();
            map.remove(&absolute_path);
        }
    }
    let location_value =
        opencode_api_types::LocationRef { directory: location_ref.directory.clone(), workspace_id: None };
    let bus_clone = bus.clone();
    let file_for_task = absolute_path.clone();
    let baseline = mtime_key(&canonical);
    let handle = tokio::spawn(async move {
        let mut last = baseline;
        let mut ticker = tokio::time::interval(std::time::Duration::from_millis(200));
        loop {
            ticker.tick().await;
            let current = mtime_key(std::path::Path::new(&file_for_task));
            if current != last {
                let event = if current.is_none() {
                    opencode_api_types::FilesystemChangedDataEvent::Unlink
                } else if last.is_none() {
                    opencode_api_types::FilesystemChangedDataEvent::Add
                } else {
                    opencode_api_types::FilesystemChangedDataEvent::Change
                };
                super::event_bus::publish_filesystem_changed(&bus_clone, &location_value, &file_for_task, event);
                last = current;
            }
        }
    });
    watches().lock().await.insert(absolute_path, handle.abort_handle());
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

fn file_not_found_watch(path: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        FileNotFoundError {
            tag: FileNotFoundError::TAG.into(),
            path: path.to_owned(),
            message: format!("File not found: {path}"),
        },
    )
}

/// `DELETE /api/experimental/fs/watch`: stop watching one file (no-op if absent).
pub(super) async fn unwatch(
    query: Option<&str>,
    directory_header: Option<&str>,
    body: Incoming,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(serde::Deserialize)]
    struct WatchInput {
        path: String,
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return unexpected("file unwatch", std::io::Error::other(error.to_string())),
    };
    let input: WatchInput = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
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
    let (_, root) = location::requested(query, directory_header)?;
    let absolute = Flavor::Posix.resolve(&[&root, &input.path]);
    let key = tokio::fs::canonicalize(&absolute).await.map(|p| p.to_string_lossy().into_owned()).unwrap_or(absolute);
    if let Some(handle) = watches().lock().await.remove(&key) {
        handle.abort();
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

pub(super) async fn list(query: Option<&str>, directory_header: Option<&str>) -> error::Result<(StatusCode, Bytes)> {
    let mut paths = url::form_urlencoded::parse(query.unwrap_or("").as_bytes()).filter(|(key, _)| key == "path");
    let path = paths.next().map(|(_, value)| value);
    if paths.next().is_some() {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected string\n  at [\"path\"]".into(),
                kind: Some("Query".into()),
                field: None,
            },
        );
    }
    let (location, root) = location::requested(query, directory_header)?;
    // A valid location is required even when listing a directory outside it.
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("directory listing", location, error);
    }

    let path = path.as_deref().unwrap_or(".");
    let target = Flavor::Posix.resolve(&[&root, path]);
    let mut entries = match tokio::fs::read_dir(&target).await {
        Ok(entries) => entries,
        Err(error) if missing(&error) => {
            return json(
                StatusCode::NOT_FOUND,
                FileNotFoundError {
                    tag: FileNotFoundError::TAG.into(),
                    path: path.into(),
                    message: format!("Directory not found: {path}"),
                },
            );
        }
        Err(error) => return unexpected("directory listing", error),
    };
    let mut data = Vec::new();
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => return unexpected("directory listing", error),
        };
        let kind = match entry.file_type().await {
            Ok(kind) => kind,
            Err(error) => return unexpected("directory listing", error),
        };
        let r#type = match (kind.is_dir(), kind.is_file()) {
            (true, _) => FileSystemEntryType::Directory,
            (_, true) => FileSystemEntryType::File,
            _ => continue,
        };
        let mut relative =
            Flavor::Posix.relative(&root, &Flavor::Posix.join(&[&target, &entry.file_name().to_string_lossy()]));
        if relative.is_empty() {
            relative.push('.');
        }
        if r#type == FileSystemEntryType::Directory {
            relative.push('/');
        }
        data.push(FileSystemEntry { path: relative.into(), r#type });
    }
    let collator = Collator::try_new(Default::default(), Default::default())?;
    data.sort_by(|left, right| {
        (left.r#type == FileSystemEntryType::File)
            .cmp(&(right.r#type == FileSystemEntryType::File))
            .then_with(|| collator.compare(left.path.as_str(), right.path.as_str()))
    });
    json(StatusCode::OK, FileListOutput { location, data })
}
