//! Integration discovery/connect (`Integration` service subset): the preview
//! registers no provider plugins, so the catalog is empty exactly like a TS
//! location before plugin activation; connect attempts fail with the same
//! not-found errors. Well-known discovery fetches the manifest URL and fails
//! as `well_known_discovery` when it cannot load.

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    IntegrationAttemptNotFoundError, IntegrationInfo, IntegrationMethodNotFoundError, IntegrationNotFoundError,
    InvalidRequestError, TaggedError,
};
use opencode_util::error;

use super::session_store::Store;
use super::{json, location};

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        IntegrationNotFoundError {
            tag: IntegrationNotFoundError::TAG.into(),
            integration_id: id.to_owned(),
            message: format!("Integration not found: {id}"),
        },
    )
}

fn attempt_not_found(integration_id: &str, attempt_id: &str, what: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        IntegrationAttemptNotFoundError {
            tag: IntegrationAttemptNotFoundError::TAG.into(),
            integration_id: integration_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            message: format!("{what} attempt not found: {attempt_id}"),
        },
    )
}

fn method_not_found(integration_id: &str, method_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        IntegrationMethodNotFoundError {
            tag: IntegrationMethodNotFoundError::TAG.into(),
            integration_id: integration_id.to_owned(),
            method_id: method_id.to_owned(),
            message: format!("Integration method not found: {method_id}"),
        },
    )
}

async fn located(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    operation: &str,
) -> error::Result<Result<(opencode_api_types::LocationPublicRef, String), (StatusCode, Bytes)>> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        let _ = operation;
        return Ok(Err(location::lookup_error("integration lookup", location_ref, error)?));
    }
    let _ = super::startup::resolve_and_persist_best_effort(store, &root).await;
    Ok(Ok((location_ref, root)))
}

/// `GET /api/integration`: no plugin integrations are registered.
pub(super) async fn list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration list").await? {
        Ok((location_ref, _)) => json(
            StatusCode::OK,
            opencode_api_types::IntegrationListOutput { location: location_ref, data: Vec::<IntegrationInfo>::new() },
        ),
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/integration/:integrationID`
pub(super) async fn get(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration get").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn connect_key(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = body;
    match located(query, directory, store, "integration connect key").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn oauth_connect(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = body;
    match located(query, directory, store, "integration oauth connect").await? {
        Ok(_) => {
            // TS dies here (no integration check in the handler): surface the
            // same opaque 500 the protocol layer produces for defects.
            let _ = id;
            super::unexpected("integration oauth connect", std::io::Error::other("Integration not found"))
        }
        Err(reply) => Ok(reply),
    }
}

async fn oauth_status(
    id: &str,
    _attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration oauth status").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn oauth_complete(
    id: &str,
    _attempt_id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = body;
    match located(query, directory, store, "integration oauth complete").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn oauth_cancel(
    id: &str,
    _attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration oauth cancel").await? {
        Ok(_) => {
            let _ = id;
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

async fn command_connect(
    id: &str,
    method_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = method_id;
    match located(query, directory, store, "integration command connect").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn command_status(
    id: &str,
    _attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration command status").await? {
        Ok(_) => not_found(id),
        Err(reply) => Ok(reply),
    }
}

async fn command_cancel(
    id: &str,
    attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = (id, attempt_id);
    match located(query, directory, store, "integration command cancel").await? {
        Ok(_) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/integration/wellknown`: fetch the manifest; any
/// load failure is `well_known_discovery` with TS's message shape.
pub(super) async fn wellknown_add(
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(serde::Deserialize)]
    struct Input {
        url: String,
    }
    use http_body_util::BodyExt as _;
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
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
    match located(query, directory, store, "integration wellknown").await? {
        Ok(_) => {
            let base = input.url.trim_end_matches('/');
            let manifest = format!("{base}/.well-known/opencode");
            let fetched = fetch_manifest(&manifest).await.is_ok();
            if fetched {
                Ok((StatusCode::NO_CONTENT, Bytes::new()))
            } else {
                json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!("Failed to load wellknown manifest from {manifest}"),
                        kind: Some("well_known_discovery".into()),
                        field: None,
                    },
                )
            }
        }
        Err(reply) => Ok(reply),
    }
}

async fn fetch_manifest(url: &str) -> Result<(), String> {
    // Plain-HTTP fetch with a short timeout; HTTPS origins fail to connect in
    // this headless preview (no TLS stack wired), which surfaces as the same
    // `well_known_discovery` load failure TS reports for unreachable hosts.
    let parsed = opencode_api_types::js::parse_url(url).map_err(|error| error.to_string())?;
    if parsed.scheme() != "http" {
        return Err("unsupported scheme".into());
    }
    let host = parsed.host_str().ok_or_else(|| "missing host".to_owned())?;
    let port = parsed.port().unwrap_or(80);
    let mut stream =
        tokio::time::timeout(std::time::Duration::from_secs(5), tokio::net::TcpStream::connect((host, port)))
            .await
            .map_err(|_| "connect timed out".to_owned())?
            .map_err(|error| error.to_string())?;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let request = format!("GET {} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n", parsed.path());
    stream.write_all(request.as_bytes()).await.map_err(|error| error.to_string())?;
    let mut response = String::new();
    stream.read_to_string(&mut response).await.map_err(|error| error.to_string())?;
    if response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200") {
        Ok(())
    } else {
        Err("non-200 status".into())
    }
}

pub(super) async fn dispatch(
    method: &hyper::Method,
    id: &str,
    suffix: &str,
    body: Option<Incoming>,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    use hyper::Method;
    let query_owned = query.map(ToOwned::to_owned);
    let directory_owned = directory.map(ToOwned::to_owned);
    let query_ref = query_owned.as_deref();
    let directory_ref = directory_owned.as_deref();
    match (method, suffix) {
        (&Method::POST, "connect/key") => {
            connect_key(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store).await
        }
        (&Method::POST, "connect/external") => {
            connect_key(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store).await
        }
        (&Method::POST, "connect/oauth") => {
            oauth_connect(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store).await
        }
        (&Method::GET, rest) if rest.starts_with("connect/oauth/") => {
            let attempt = &rest["connect/oauth/".len()..];
            oauth_status(id, attempt, query_ref, directory_ref, store).await
        }
        (&Method::POST, rest) if rest.starts_with("connect/oauth/") && rest.ends_with("/complete") => {
            let attempt = &rest["connect/oauth/".len()..rest.len() - "/complete".len()];
            oauth_complete(id, attempt, body.unwrap_or_else(empty_body), query_ref, directory_ref, store).await
        }
        (&Method::DELETE, rest) if rest.starts_with("connect/oauth/") => {
            oauth_cancel(id, &rest["connect/oauth/".len()..], query_ref, directory_ref, store).await
        }
        (&Method::POST, "connect/command") => {
            let method_id = "";
            command_connect(id, method_id, query_ref, directory_ref, store).await
        }
        (&Method::GET, rest) if rest.starts_with("connect/command/") => {
            command_status(id, &rest["connect/command/".len()..], query_ref, directory_ref, store).await
        }
        (&Method::DELETE, rest) if rest.starts_with("connect/command/") => {
            command_cancel(id, &rest["connect/command/".len()..], query_ref, directory_ref, store).await
        }
        _ => {
            let _ = (attempt_not_found(id, "", "OAuth"), method_not_found(id, ""));
            not_found(id)
        }
    }
}

fn empty_body() -> Incoming {
    // A drained marker: callers only reach dispatch with a real body; this is
    // only hit for bodyless methods where the payload is ignored.
    unreachable!("dispatch requires a body for POST routes")
}
