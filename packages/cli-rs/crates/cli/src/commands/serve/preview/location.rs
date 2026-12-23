use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use hyper::StatusCode;
use hyper::body::Bytes;
use opencode_api_types::{
    LocationNotFoundError, LocationPublicInfo, LocationPublicInfoProject, LocationPublicRef, ProjectID, TaggedError,
    js::{self, UrlError},
};
use opencode_util::error;
use opencode_util::path::Flavor;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
#[cfg(unix)]
use rustix::fs::{Access, access};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{json, missing, unexpected};

/// Locations whose services have booted in this process (`LocationServiceMap`
/// cache keys subset): `GET /api/debug/location` lists exactly these, while
/// session creation alone does not boot them. Canonical directory refs,
/// sorted on read for determinism.
static BOOTED_LOCATIONS: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeSet<String>>> =
    std::sync::OnceLock::new();

fn booted_locations() -> &'static std::sync::Mutex<std::collections::BTreeSet<String>> {
    BOOTED_LOCATIONS.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeSet::new()))
}

/// Mark `directory` as booted (TS location services cached for this ref).
/// Returns true only when this call newly booted it (first announcement).
/// A fresh boot also seeds the VCS cold-read counter (TS provider
/// registration lands asynchronously after the location graph boots).
pub(super) fn mark_booted(directory: &str) -> bool {
    let newly = match booted_locations().lock() {
        Ok(mut guard) => guard.insert(directory.to_owned()),
        Err(_) => false,
    };
    if newly && let Ok(mut guard) = vcs_reads().lock() {
        guard.insert(directory.to_owned(), 0);
    }
    newly
}

/// Drop `directory` from the booted set (`debug.location.evict`).
pub(super) fn evict(directory: &str) {
    if let Ok(mut guard) = booted_locations().lock() {
        guard.remove(directory);
    }
    if let Ok(mut guard) = vcs_reads().lock() {
        guard.remove(directory);
    }
}

/// Per-location count of scoped VCS reads this process (TS provider
/// registration lands asynchronously after the first scoped read:
/// `Vcs.state` starts empty and `ctx.vcs.transform` registers the git
/// provider from the location plugin graph, so the first read answers
/// as if no provider were selected and later reads resolve it).
static VCS_READS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, u64>>> =
    std::sync::OnceLock::new();

fn vcs_reads() -> &'static std::sync::Mutex<std::collections::HashMap<String, u64>> {
    VCS_READS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Record one scoped VCS read for `directory` and return its 0-based
/// ordinal. Ordinals 0 and 1 are the cold window (no provider selected
/// yet); TS lands registration asynchronously, so the exact edge varies
/// by timing — two cold reads is the harness-observed shape.
pub(super) fn note_vcs_read(directory: &str) -> u64 {
    match vcs_reads().lock() {
        Ok(mut guard) => {
            let entry = guard.entry(directory.to_owned()).or_insert(0);
            let ordinal = *entry;
            *entry += 1;
            ordinal
        }
        Err(_) => 0,
    }
}

/// Whether the VCS provider is selected for `directory` (TS `selected()`):
/// true once at least two scoped reads happened before this one. Kept for
/// callers that already consumed their ordinal via `note_vcs_read`.
#[allow(dead_code)]
pub(super) fn vcs_provider_ready(directory: &str) -> bool {
    vcs_reads().lock().map(|guard| guard.get(directory).copied().unwrap_or(0) >= 2).unwrap_or(false)
}

/// Whether `directory` has booted in this process (TS location services
/// cached for this ref; gates VCS provider selection).
pub(super) fn is_booted(directory: &str) -> bool {
    booted_locations().lock().map(|guard| guard.contains(directory)).unwrap_or(false)
}

/// Booted location directories, sorted (`debug.location` list).
pub(super) fn booted() -> Vec<String> {
    booted_locations().lock().map(|guard| guard.iter().cloned().collect()).unwrap_or_default()
}

pub(super) async fn get(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &super::session_store::Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let (location, root) = requested(query, directory_header)?;
    if let Err(error) = readable(&root) {
        return lookup_error("location lookup", location, error);
    }
    match super::startup::resolve_and_persist(store, &root).await {
        Ok(project) => {
            // First boot announces the location's artifact providers and
            // plugin inventory once (TS `State.changes` first notifications).
            if mark_booted(&location.directory.0) {
                let location_ref =
                    opencode_api_types::LocationRef { directory: location.directory.clone(), workspace_id: None };
                // TS activates the plugin graph as part of location boot; the
                // preview must do the same so later event subscribers observe
                // only runtime changes, not setup transforms.
                let _ = super::plugin::loaded_all(&root).await;
                super::event_bus::publish_artifact_updated(bus, &location_ref);
                super::event_bus::publish_plugin_updated(bus, &location_ref);
            }
            json(StatusCode::OK, LocationPublicInfo { directory: location.directory, project })
        }
        Err(error) => unexpected("project resolution", io::Error::other(error.to_string())),
    }
}

pub(super) fn requested(
    query: Option<&str>,
    directory_header: Option<&str>,
) -> io::Result<(LocationPublicRef, String)> {
    let query =
        url::form_urlencoded::parse(query.unwrap_or("").as_bytes()).find(|(key, _)| key == "location[directory]");
    let header = directory_header.filter(|header| !header.is_empty());
    let decoded = header.and_then(js::decode_component);
    from_directory(
        query
            .as_ref()
            .map(|(_, value)| value.as_ref())
            .filter(|value| !value.is_empty())
            .or(decoded.as_deref())
            .or(header),
    )
}

pub(super) fn from_directory(directory: Option<&str>) -> io::Result<(LocationPublicRef, String)> {
    let cwd = std::env::current_dir()?;
    let cwd = cwd.to_string_lossy();
    let directory = Flavor::Posix.normalize(directory.unwrap_or(&cwd));
    let directory = if directory == "/" { directory } else { directory.trim_end_matches('/').to_owned() };
    let root = Flavor::Posix.resolve(&[&cwd, &directory]);
    Ok((LocationPublicRef { directory: directory.into() }, root))
}

pub(super) fn readable(root: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        access(root, Access::READ_OK).map_err(io::Error::from)
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(root).map(|_| ())
    }
}

pub(super) fn lookup_error(
    operation: &str,
    location: LocationPublicRef,
    error: io::Error,
) -> error::Result<(StatusCode, Bytes)> {
    if !missing(&error) {
        return unexpected(operation, error);
    }
    json(
        StatusCode::NOT_FOUND,
        LocationNotFoundError {
            tag: LocationNotFoundError::TAG.into(),
            message: format!("Location not found: {}", location.directory.0),
            location,
        },
    )
}

pub(super) async fn resolve_project(root: &str) -> io::Result<LocationPublicInfoProject> {
    // The public Location stays lexical; project discovery operates on the real path.
    let directory = tokio::fs::canonicalize(root).await?;
    for ancestor in directory.ancestors() {
        if tokio::fs::try_exists(ancestor.join(".git")).await.unwrap_or(false) {
            if let Some(project) = git_project(&ancestor.to_string_lossy()).await? {
                return Ok(project);
            }
            break;
        }
        if tokio::fs::try_exists(ancestor.join(".hg")).await.unwrap_or(false) {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "Mercurial project identity is not in the native preview",
            ));
        }
    }
    let directory = directory.to_string_lossy();
    Ok(LocationPublicInfoProject {
        id: identity("directory", &directory),
        directory: directory.as_ref().into(),
        canonical: directory.as_ref().into(),
    })
}

async fn git_project(cwd: &str) -> io::Result<Option<LocationPublicInfoProject>> {
    let Some((_, paths)) = git(cwd, &["rev-parse", "--git-dir", "--git-common-dir", "--show-toplevel"]).await else {
        return Ok(None);
    };
    // Git may report both metadata directories even when --show-toplevel fails (e.g. a bare repository).
    let mut paths = paths.lines();
    let Some((git_dir, common_dir)) =
        paths.next().zip(paths.next()).filter(|(git, common)| !git.is_empty() && !common.is_empty())
    else {
        return Ok(None);
    };
    let directory = Flavor::Posix.resolve(&[cwd, paths.next().unwrap_or("")]);
    let common_dir = Flavor::Posix.resolve(&[cwd, common_dir]);
    let mut id = git_text(&directory, &["remote", "get-url", "origin"]).await.as_deref().and_then(remote_identity);
    if id.is_none() {
        id = cached_identity(&Path::new(&common_dir).join("opencode")).await;
    }
    if id.is_none() {
        let roots = git_text(&directory, &["rev-list", "--max-parents=0", "HEAD"]).await;
        id = roots
            .as_deref()
            .and_then(|text| text.lines().map(str::trim).filter(|root| !root.is_empty()).min())
            .map(Into::into);
    }
    let canonical = if Flavor::Posix.resolve(&[cwd, git_dir]) == common_dir {
        directory.clone()
    } else {
        let worktrees = git_text(&directory, &["worktree", "list", "--porcelain"]).await;
        let main = worktrees.as_deref().and_then(|text| text.lines().find_map(|line| line.strip_prefix("worktree ")));
        Flavor::Posix.resolve(&[&directory, main.map_or("", |path| path.trim_matches(js::is_whitespace))])
    };
    let id = match id {
        Some(id) => id,
        None => match tokio::fs::canonicalize(&canonical).await {
            Ok(real) => identity("directory", &real.to_string_lossy()),
            Err(error) if missing(&error) || error.kind() == ErrorKind::PermissionDenied => {
                identity("directory", &canonical)
            }
            Err(error) => return Err(error),
        },
    };
    Ok(Some(LocationPublicInfoProject { id, directory: directory.into(), canonical: canonical.into() }))
}

async fn cached_identity(path: &Path) -> Option<ProjectID> {
    // Opening a FIFO as a file would block a Tokio worker even after stdin EOF.
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let mut file = options.open(path).await.ok()?;
    if !file.metadata().await.ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let value = text.trim_matches(js::is_whitespace);
    (!value.is_empty() && !value.bytes().any(|byte| byte.is_ascii_control())).then(|| value.into())
}

async fn git_text(cwd: &str, args: &[&str]) -> Option<String> {
    let (status, stdout) = git(cwd, args).await?;
    status.success().then_some(stdout)
}

async fn git(cwd: &str, args: &[&str]) -> Option<(ExitStatus, String)> {
    let output = Command::new("git")
        .arg("--no-pager")
        .args(args)
        .current_dir(cwd)
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        // History walks in partial clones must not fetch missing objects.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    Some((output.status, String::from_utf8_lossy(&output.stdout).into_owned()))
}

fn remote_identity(input: &str) -> Option<ProjectID> {
    let value = input.trim_matches(js::is_whitespace);
    let parsed = js::parse_url(value);
    let (host, path) = match &parsed {
        Ok(url) if url.scheme() != "file" => (url.host_str()?, url.path()),
        Ok(_) | Err(UrlError::NonAsciiHost(_)) => return None,
        Err(UrlError::Invalid(_)) => {
            let (host, path) = value.split_once(':')?;
            if host.contains('/') || path.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
                return None;
            }
            let host = host
                .split_once('@')
                .filter(|(user, host)| !user.is_empty() && !host.is_empty())
                .map_or(host, |(_, host)| host);
            (host, path)
        }
    };
    let path = path.trim_start_matches('/');
    let path = path.strip_suffix(".git/").or_else(|| path.strip_suffix(".git")).unwrap_or(path).trim_end_matches('/');
    (!host.is_empty() && !path.is_empty()).then(|| identity("git-remote", &format!("{}/{path}", host.to_lowercase())))
}

fn identity(kind: &str, value: &str) -> ProjectID {
    // SHA-1 is the existing wire identity, not an authentication primitive.
    let input = format!("{kind}:{value}");
    let bytes = digest(&SHA1_FOR_LEGACY_USE_ONLY, input.as_bytes());
    bytes.as_ref().iter().map(|byte| format!("{byte:02x}")).collect::<String>().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_identity_normalizes_git_transports_without_using_local_paths() {
        let scp = remote_identity("git@EXAMPLE.invalid:team/repo.git").unwrap();
        assert_eq!(remote_identity("https://example.invalid:8443/team/repo.git/"), Some(scp.clone()));
        assert_eq!(remote_identity("ssh://git@example.invalid/team/repo"), Some(scp.clone()));
        assert_ne!(remote_identity("https://example.invalid/team/repo.git//"), Some(scp));
        assert_eq!(remote_identity("file://example.invalid/team/repo.git"), None);
        assert_eq!(remote_identity("../team/repo.git"), None);
        assert_eq!(remote_identity("ssh://example.invalid/"), None);
    }
}
