//! Integration discovery/connect (`Integration` service subset).
//!
//! The catalog mirrors TS composition: the models.dev plugin registers
//! `{key, env}` per bundled provider with a non-empty environment, then the
//! builtin provider plugins' integration transforms replace/add their methods
//! (oauth/external extras, renamed keys/envs). `list` projects saved
//! credentials (newest first) plus env vars present in the process
//! environment as connections. `connect/key` and `connect/external` create
//! and persist credentials like TS (form-answer validation, default labels,
//! `credential.updated`/`switched` events); oauth/command attempts keep the
//! preview's existing not-found behavior. Well-known discovery fetches the
//! manifest URL and fails as `well_known_discovery` when it cannot load.

use std::collections::HashMap;
use std::path::PathBuf;

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    ConnectionCredentialInfo, ConnectionCredentialInfoMethod, ConnectionEnvInfo, ConnectionInfo, CredentialEntry,
    FormField, FormOption, FormStringField, FormWhen, FormWhenOp, FormWhenValue, IntegrationAttemptNotFoundError,
    IntegrationEnvMethod, IntegrationExternalMethod, IntegrationInfo, IntegrationKeyMethod, IntegrationMethod,
    IntegrationMethodNotFoundError, IntegrationNotFoundError, IntegrationOAuthMethod, InvalidRequestError, TaggedError,
    tag,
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

/// `GET /api/integration`: builtin catalog (models.dev base + plugin transforms).
pub(super) async fn list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration list").await? {
        Ok((location_ref, root)) => {
            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
            let data = catalog(store, &entries, &root).await;
            json(StatusCode::OK, opencode_api_types::IntegrationListOutput { location: location_ref, data })
        }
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
        Ok((location_ref, root)) => {
            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
            match catalog(store, &entries, &root).await.into_iter().find(|item| item.id.as_str() == id) {
                Some(info) => json(
                    StatusCode::OK,
                    opencode_api_types::IntegrationGetOutput { location: location_ref, data: info },
                ),
                None => not_found(id),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// The builtin integration catalog (TS `Integration.list`): models.dev base
/// (`{key, env}` per provider with an environment), builtin plugin transforms
/// (provider oauth/external methods, websearch keys), then the config
/// provider plugin's layer; sorted by name like TS `localeCompare`
/// (approximated with a case-insensitive key; see MAP).
pub(super) async fn catalog(
    store: &Store,
    entries: &[opencode_api_types::ConfigEntry],
    root: &str,
) -> Vec<IntegrationInfo> {
    let saved = store.credential_all().await.unwrap_or_default();
    let mut by_integration: HashMap<String, Vec<CredentialEntry>> = HashMap::new();
    for entry in saved {
        by_integration.entry(entry.integration_id.as_str().to_owned()).or_default().push(entry);
    }
    let mut out: Vec<IntegrationInfo> = Vec::new();
    for (info, _models, environment) in super::catalogs::models_dev_snapshots() {
        if environment.is_empty() {
            continue;
        }
        let id = info.id.as_str().to_owned();
        let mut item = IntegrationInfo {
            id: id.clone().into(),
            name: info.name.clone(),
            metadata: None,
            methods: vec![
                IntegrationMethod::Key(IntegrationKeyMethod { r#type: tag::Key, label: None, form: None }),
                IntegrationMethod::Env(IntegrationEnvMethod { r#type: tag::Env, names: environment.clone() }),
            ],
            connections: Vec::new(),
        };
        apply_builtin_transform(&mut item);
        out.push(item);
    }
    // Entries only a builtin plugin registers (no models.dev environment).
    for id in PLUGIN_ONLY {
        if out.iter().any(|item| item.id.as_str() == id) {
            continue;
        }
        let mut item = IntegrationInfo {
            id: (*id).into(),
            name: (*id).to_owned(),
            metadata: None,
            methods: Vec::new(),
            connections: Vec::new(),
        };
        apply_builtin_transform(&mut item);
        out.push(item);
    }
    if !root.is_empty() {
        let ops = super::pluginexec::integration_ops_for_root(root).await;
        apply_plugin_ops(&mut out, &ops);
    }
    apply_config_layer(&mut out, entries);
    for item in &mut out {
        let environment = item
            .methods
            .iter()
            .find_map(|method| match method {
                IntegrationMethod::Env(env) => Some(env.names.clone()),
                _ => None,
            })
            .unwrap_or_default();
        item.connections = connections_for(item.id.as_str(), &environment, &by_integration);
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.as_str().cmp(b.id.as_str()))
    });
    out
}

const PLUGIN_ONLY: [&str; 10] = [
    "claude-agent",
    "exa",
    "firecrawl",
    "google-ai-plan",
    "kong",
    "litellm",
    "parallel",
    "portkey",
    "tavily",
    "tinyfish",
];

/// Applies plugin-registered integration editor operations (TS plugin
/// `integration.transform` running over the builtin catalog state):
/// method upserts with `sameMethod` replacement, ref renames, removals.
/// Entries a plugin creates start as `{id, name: id}` like TS `ensure`.
fn apply_plugin_ops(out: &mut Vec<IntegrationInfo>, ops: &[super::pluginexec::IntegrationOp]) {
    use super::pluginexec::IntegrationOp;
    fn ensure<'a>(out: &'a mut Vec<IntegrationInfo>, id: &str) -> &'a mut IntegrationInfo {
        if !out.iter().any(|item| item.id.as_str() == id) {
            out.push(IntegrationInfo {
                id: id.into(),
                name: id.to_owned(),
                metadata: None,
                methods: Vec::new(),
                connections: Vec::new(),
            });
        }
        out.iter_mut().find(|item| item.id.as_str() == id).expect("just ensured")
    }
    for op in ops {
        match op {
            IntegrationOp::Method { integration_id, method, .. } => {
                let Ok(parsed) = serde_json::from_value::<IntegrationMethod>(method.clone()) else {
                    continue;
                };
                let item = ensure(out, integration_id);
                upsert_method(item, parsed);
            }
            IntegrationOp::Update { id, name } => {
                let item = ensure(out, id);
                if !name.is_empty() {
                    item.name = name.clone();
                }
            }
            IntegrationOp::Remove { id } => {
                out.retain(|item| item.id.as_str() != id.as_str());
            }
            IntegrationOp::MethodRemove { integration_id, method } => {
                let Ok(parsed) = serde_json::from_value::<IntegrationMethod>(method.clone()) else {
                    continue;
                };
                if let Some(item) = out.iter_mut().find(|item| item.id.as_str() == integration_id.as_str()) {
                    item.methods.retain(|existing| !same_method(existing, &parsed));
                }
            }
        }
    }
}

/// TS config provider plugin (`opencode.config.provider`): a configured
/// provider without an integration gains a manual-key method; a configured
/// name/env overlays the existing entry (last document wins).
fn apply_config_layer(out: &mut Vec<IntegrationInfo>, entries: &[opencode_api_types::ConfigEntry]) {
    for entry in entries {
        let opencode_api_types::ConfigEntry::Document(document) = entry else { continue };
        let Some(providers) = &document.info.providers else { continue };
        for (id, provider) in providers {
            if provider.identity.is_some() && !out.iter().any(|item| item.id.as_str() == id.as_str()) {
                continue;
            }
            if !out.iter().any(|item| item.id.as_str() == id.as_str()) {
                out.push(IntegrationInfo {
                    id: id.clone().into(),
                    name: id.as_str().to_owned(),
                    metadata: None,
                    methods: vec![key_method(Some("Manually enter API Key"), None)],
                    connections: Vec::new(),
                });
            }
            let item = out.iter_mut().find(|item| item.id.as_str() == id.as_str()).expect("just ensured");
            if let Some(name) = &provider.name
                && !name.is_empty()
            {
                item.name = name.clone();
            }
            if let Some(env) = &provider.env {
                upsert_method(
                    item,
                    IntegrationMethod::Env(IntegrationEnvMethod { r#type: tag::Env, names: env.clone() }),
                );
            }
        }
    }
}

/// Runtime-only per-connection statuses (TS `statuses` map): keyed by
/// `<integrationID>:<connection key>`; projected onto connections in the
/// catalog and reported by `connection.status` changes.
fn connection_statuses()
-> &'static std::sync::Mutex<std::collections::HashMap<String, opencode_api_types::ConnectionStatus>> {
    static STATUSES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, opencode_api_types::ConnectionStatus>>,
    > = std::sync::OnceLock::new();
    STATUSES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn connection_key(connection: &serde_json::Value) -> String {
    match connection.get("type").and_then(|v| v.as_str()) {
        Some("credential") => {
            format!("credential:{}", connection.get("id").and_then(|v| v.as_str()).unwrap_or_default())
        }
        Some("env") => format!("env:{}", connection.get("name").and_then(|v| v.as_str()).unwrap_or_default()),
        _ => String::new(),
    }
}

/// TS `Integration.connection.status` bookkeeping: records (or clears, when
/// `status` is absent/null) the connection's status; returns whether the
/// stored value changed (the caller publishes `integration.updated`).
pub(super) fn set_connection_status(input: &serde_json::Value) -> bool {
    let integration_id = input.get("integrationID").and_then(|v| v.as_str()).unwrap_or_default();
    let Some(connection) = input.get("connection") else { return false };
    let key = format!("{integration_id}:{}", connection_key(connection));
    if key.ends_with(':') {
        return false;
    }
    let next = input
        .get("status")
        .and_then(|v| serde_json::from_value::<opencode_api_types::ConnectionStatus>(v.clone()).ok());
    let mut guard = connection_statuses().lock().expect("connection statuses poisoned");
    match next {
        Some(status) => {
            if guard.get(&key) == Some(&status) {
                return false;
            }
            guard.insert(key, status);
            true
        }
        None => guard.remove(&key).is_some(),
    }
}

fn stored_status(integration_id: &str, connection: &ConnectionInfo) -> Option<opencode_api_types::ConnectionStatus> {
    let key = format!("{integration_id}:{}", connection_key(&serde_json::to_value(connection).unwrap_or_default()));
    connection_statuses().lock().ok()?.get(&key).cloned()
}

fn connections_for(
    integration_id: &str,
    environment: &[String],
    saved: &HashMap<String, Vec<CredentialEntry>>,
) -> Vec<ConnectionInfo> {
    let mut connections: Vec<ConnectionInfo> = Vec::new();
    if let Some(entries) = saved.get(integration_id) {
        // TS lists saved credentials newest first (`toReversed`).
        for entry in entries.iter().rev() {
            let method = match entry.value.tag() {
                "oauth" => ConnectionCredentialInfoMethod::Oauth,
                "external" => ConnectionCredentialInfoMethod::External,
                _ => ConnectionCredentialInfoMethod::Key,
            };
            let info = ConnectionCredentialInfo {
                r#type: tag::Credential,
                id: entry.id.clone(),
                label: entry.label.clone(),
                method,
                status: None,
                experimental: None,
            };
            let info = {
                let mut info = info;
                info.status = stored_status(integration_id, &ConnectionInfo::Credential(info.clone()));
                info
            };
            connections.push(ConnectionInfo::Credential(info));
        }
    }
    for name in environment {
        if std::env::var(name).is_ok_and(|value| !value.is_empty()) {
            let mut info = ConnectionEnvInfo { r#type: tag::Env, name: name.clone(), status: None };
            info.status = stored_status(integration_id, &ConnectionInfo::Env(info.clone()));
            connections.push(ConnectionInfo::Env(info));
        }
    }
    connections
}

/// TS builtin provider plugins' `ctx.integration.transform` method updates,
/// ported as data (functions stay in TS; only the wire shapes remain).
fn apply_builtin_transform(item: &mut IntegrationInfo) {
    match item.id.as_str() {
        "amazon-bedrock" => {
            upsert_method(item, env_method(["AWS_BEARER_TOKEN_BEDROCK"]));
            upsert_method(item, key_method(Some("Bedrock API key"), None));
            upsert_method(
                item,
                external_method("aws-profile", "AWS profile (SSO or named profile)", Some(vec![aws_profile_field()])),
            );
        }
        "claude-agent" => {
            item.name = "Claude Agent".into();
            upsert_method(item, external_method("claude-login", "Claude Code login (claude auth login)", None));
        }
        "digitalocean" => {
            upsert_method(item, oauth_method("browser", "Login with DigitalOcean", None));
        }
        "github-copilot" => {
            remove_method(item, "key");
            upsert_method(item, env_method(["COPILOT_GITHUB_TOKEN"]));
            upsert_method(item, oauth_method("device", "Login with GitHub Copilot", Some(copilot_form())));
        }
        "gitlab" => {
            let url = std::env::var("GITLAB_INSTANCE_URL").unwrap_or_else(|_| "https://gitlab.com".into());
            let field = string_field(FormStringField {
                key: "instanceUrl".into(),
                title: Some("GitLab instance URL".into()),
                description: Some("Leave the default to use gitlab.com, or enter your self-managed GitLab URL.".into()),
                placeholder: Some(url.clone()),
                default: Some(url),
                pattern: Some("^https?://\\S+$".into()),
                ..Default::default()
            });
            upsert_method(item, oauth_method("pkce", "Login with GitLab (OAuth)", Some(vec![field])));
        }
        "google-ai-plan" => {
            item.name = "Google AI Ultra plan".into();
            upsert_method(item, oauth_method("google", "Sign in with Google (AI Ultra)", None));
        }
        "google" => {
            item.name = "Gemini API key".into();
            upsert_method(item, key_method(Some("Gemini API key"), None));
        }
        "google-vertex" => {
            upsert_method(item, env_method(["GOOGLE_VERTEX_API_KEY"]));
            upsert_method(
                item,
                external_method(
                    "google-adc",
                    "Google Cloud credentials (gcloud auth or environment)",
                    Some(vertex_form()),
                ),
            );
        }
        "litellm" => {
            item.name = "LiteLLM".into();
            let preset = litellm_preset();
            let form = if preset { None } else { Some(vec![litellm_url_field()]) };
            // TS registers oauth before the models.dev key/env pair lands.
            item.methods = vec![
                oauth_method("browser", "Sign in with LiteLLM", form.clone()),
                key_method(Some("LiteLLM API key"), form),
                env_method(["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]),
            ];
        }
        "openai" => {
            upsert_method(item, oauth_method("chatgpt-token-sharing", "Sign in with ChatGPT", None));
            upsert_method(item, oauth_method("chatgpt-browser", "Codex browser (legacy)", None));
            upsert_method(item, oauth_method("chatgpt-headless", "Codex device code (legacy)", None));
        }
        "opencode" => {
            upsert_method(item, key_method(Some("API key (service account)"), None));
            let server = string_field(FormStringField {
                key: "server".into(),
                hidden: Some(true),
                format: Some(opencode_api_types::FormStringFieldFormat::Uri),
                default: Some("https://opencode.ai/console".into()),
                ..Default::default()
            });
            upsert_method(item, oauth_method("device", "OpenCode account", Some(vec![server])));
        }
        "poe" => {
            upsert_method(item, oauth_method("browser", "Login with Poe (browser)", None));
        }
        "snowflake-cortex" => {
            upsert_method(item, key_method(Some("Paste PAT or bearer token"), Some(vec![snowflake_account_field()])));
            upsert_method(item, env_method(["SNOWFLAKE_CORTEX_TOKEN", "SNOWFLAKE_CORTEX_PAT"]));
            let mut form = vec![snowflake_account_field()];
            form.push(string_field(FormStringField {
                key: "role".into(),
                title: Some("Snowflake role (optional)".into()),
                ..Default::default()
            }));
            upsert_method(item, oauth_method("browser", "Login with Snowflake (External Browser)", Some(form)));
        }
        "xai" => {
            item.name = "xAI".into();
            upsert_method(item, key_method(Some("Manually enter API Key"), None));
            upsert_method(item, oauth_method("device", "SuperGrok Subscription", None));
        }
        "kong" => {
            item.name = "Kong AI Gateway".into();
            let preset = resolve_rooted(std::env::var("KONG_BASE_URL").ok().as_deref(), "/chat/completions").is_some();
            upsert_method(
                item,
                key_method(Some("Kong API key"), if preset { None } else { Some(vec![kong_url_field()]) }),
            );
            upsert_method(item, env_method(["KONG_API_KEY"]));
        }
        "portkey" => {
            item.name = "Portkey".into();
            let preset = resolve_rooted(std::env::var("PORTKEY_BASE_URL").ok().as_deref(), "/v1").is_some();
            upsert_method(
                item,
                key_method(Some("Portkey API key"), if preset { None } else { Some(vec![portkey_url_field()]) }),
            );
            upsert_method(item, env_method(["PORTKEY_API_KEY"]));
        }
        // WebSearch builtin providers register `{key, env:[VAR]}` under their name.
        "exa" | "firecrawl" | "parallel" | "tavily" | "tinyfish" => {
            let (name, env) = match item.id.as_str() {
                "exa" => ("Exa", "EXA_API_KEY"),
                "firecrawl" => ("Firecrawl", "FIRECRAWL_API_KEY"),
                "parallel" => ("Parallel", "PARALLEL_API_KEY"),
                "tavily" => ("Tavily", "TAVILY_API_KEY"),
                _ => ("TinyFish", "TINYFISH_API_KEY"),
            };
            item.name = name.into();
            upsert_method(item, key_method(None, None));
            upsert_method(item, env_method([env]));
        }
        _ => {}
    }
}

fn key_method(label: Option<&str>, form: Option<Vec<FormField>>) -> IntegrationMethod {
    IntegrationMethod::Key(IntegrationKeyMethod { r#type: tag::Key, label: label.map(ToOwned::to_owned), form })
}

fn env_method(names: impl IntoIterator<Item = &'static str>) -> IntegrationMethod {
    IntegrationMethod::Env(IntegrationEnvMethod {
        r#type: tag::Env,
        names: names.into_iter().map(ToOwned::to_owned).collect(),
    })
}

fn oauth_method(id: &str, label: &str, form: Option<Vec<FormField>>) -> IntegrationMethod {
    IntegrationMethod::Oauth(IntegrationOAuthMethod {
        id: id.into(),
        r#type: tag::Oauth,
        label: label.to_owned(),
        form,
    })
}

fn external_method(id: &str, label: &str, form: Option<Vec<FormField>>) -> IntegrationMethod {
    IntegrationMethod::External(IntegrationExternalMethod {
        id: id.into(),
        r#type: tag::External,
        label: label.to_owned(),
        form,
    })
}

fn same_method(a: &IntegrationMethod, b: &IntegrationMethod) -> bool {
    // TS `sameMethod`: same type, and ids equal when both present.
    a.tag() == b.tag()
        && match (a.id(), b.id()) {
            (Some(left), Some(right)) => left == right,
            _ => true,
        }
}

fn upsert_method(item: &mut IntegrationInfo, method: IntegrationMethod) {
    match item.methods.iter_mut().find(|existing| same_method(existing, &method)) {
        Some(existing) => *existing = method,
        None => item.methods.push(method),
    }
}

fn remove_method(item: &mut IntegrationInfo, kind: &str) {
    item.methods.retain(|method| method.tag() != kind);
}

fn string_field(field: FormStringField) -> FormField {
    FormField::String(field)
}

fn aws_profile_field() -> FormField {
    let profiles = aws_profiles();
    let description = if profiles.is_empty() {
        "No profiles found in your AWS configuration.".to_owned()
    } else if profiles.len() == 1 {
        "Found 1 profile in your AWS configuration.".to_owned()
    } else {
        format!("Found {} profiles in your AWS configuration.", profiles.len())
    };
    string_field(FormStringField {
        key: "profile".into(),
        title: Some("AWS profile".into()),
        description: Some(description),
        required: Some(true),
        r#type: tag::String,
        min_length: Some(1),
        pattern: Some("\\S".into()),
        placeholder: Some("Profile name".into()),
        options: Some(
            profiles
                .iter()
                .map(|profile| FormOption { value: profile.clone(), label: profile.clone(), description: None })
                .collect(),
        ),
        custom: Some(true),
        ..Default::default()
    })
}

fn aws_profiles() -> Vec<String> {
    let home = home_dir();
    let config = std::env::var_os("AWS_CONFIG_FILE").map(PathBuf::from).unwrap_or_else(|| home.join(".aws/config"));
    let credentials = std::env::var_os("AWS_SHARED_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".aws/credentials"));
    let mut names: Vec<String> = Vec::new();
    for (index, file) in [config, credentials].iter().enumerate() {
        let Ok(content) = std::fs::read_to_string(file) else { continue };
        for line in content.lines() {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix('[') else { continue };
            let Some(end) = rest.find(']') else { continue };
            let section = rest[..end].trim();
            let name = if index == 1 || section == "default" {
                section.to_owned()
            } else if let Some(stripped) = section.strip_prefix("profile ") {
                stripped.trim().to_owned()
            } else {
                continue;
            };
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names.sort();
    names
}

fn vertex_form() -> Vec<FormField> {
    let projects = gcloud_projects();
    let locations = gcloud_locations(&projects);
    let description = if projects.is_empty() {
        "No projects found in your gcloud configuration.".to_owned()
    } else if projects.len() == 1 {
        "Found 1 project in your gcloud configuration.".to_owned()
    } else {
        format!("Found {} projects in your gcloud configuration.", projects.len())
    };
    vec![
        string_field(FormStringField {
            key: "project".into(),
            title: Some("Google Cloud project".into()),
            description: Some(description),
            required: Some(true),
            r#type: tag::String,
            min_length: Some(1),
            pattern: Some("\\S".into()),
            placeholder: Some("Project ID".into()),
            default: projects.first().cloned(),
            options: Some(
                projects
                    .iter()
                    .map(|project| FormOption { value: project.clone(), label: project.clone(), description: None })
                    .collect(),
            ),
            custom: Some(true),
            ..Default::default()
        }),
        string_field(FormStringField {
            key: "location".into(),
            title: Some("Location".into()),
            description: Some(
                "global serves the most models. Use us, eu, or a single region for data residency or regional quota."
                    .into(),
            ),
            required: Some(true),
            r#type: tag::String,
            min_length: Some(1),
            pattern: Some("\\S".into()),
            placeholder: Some("Location".into()),
            default: Some(locations.first().cloned().unwrap_or_else(|| "global".into())),
            options: Some(
                locations
                    .iter()
                    .map(|location| FormOption { value: location.clone(), label: location.clone(), description: None })
                    .collect(),
            ),
            custom: Some(true),
            ..Default::default()
        }),
    ]
}

fn gcloud_dir() -> PathBuf {
    if let Some(config) = std::env::var_os("CLOUDSDK_CONFIG") {
        let text = config.to_string_lossy();
        if text == "~" {
            return home_dir();
        }
        if let Some(rest) = text.strip_prefix("~/") {
            return home_dir().join(rest);
        }
        return PathBuf::from(text.into_owned());
    }
    home_dir().join(".config/gcloud")
}

fn gcloud_configs() -> Vec<(String, String)> {
    let dir = gcloud_dir().join("configurations");
    let active = std::fs::read_to_string(gcloud_dir().join("active_config"))
        .map(|text| text.trim().to_owned())
        .ok()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "default".into());
    let active_name = format!("config_{active}");
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(ToOwned::to_owned))
        .filter(|name| name.starts_with("config_"))
        .collect();
    names.sort_by(|a, b| b.cmp(a).then_with(|| a.cmp(b)));
    names.sort_by(|a, b| (b == &active_name).cmp(&(a == &active_name)).then_with(|| a.cmp(b)));
    names
        .into_iter()
        .filter_map(|name| std::fs::read_to_string(dir.join(&name)).ok().map(|content| (name, content)))
        .collect()
}

fn config_value(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let Some((left, right)) = line.split_once('=') else { continue };
        if left.trim() == key {
            let value = right.trim().split_whitespace().next().unwrap_or_default();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn gcloud_projects() -> Vec<String> {
    let mut projects: Vec<String> = Vec::new();
    let mut push = |value: Option<String>| {
        if let Some(value) = value
            && !projects.contains(&value)
        {
            projects.push(value);
        }
    };
    push(std::env::var("GOOGLE_CLOUD_PROJECT").ok().filter(|value| !value.is_empty()));
    for (_, content) in gcloud_configs() {
        push(config_value(&content, "project"));
    }
    if let Ok(adc) = std::fs::read_to_string(gcloud_dir().join("application_default_credentials.json"))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&adc)
        && let Some(project) = value.get("quota_project_id").and_then(|item| item.as_str())
    {
        push(Some(project.to_owned()));
    }
    projects
}

fn gcloud_locations(_projects: &[String]) -> Vec<String> {
    let mut locations: Vec<String> = vec!["global".into(), "us".into(), "eu".into()];
    let regions: Vec<String> = gcloud_configs()
        .iter()
        .flat_map(|(_, content)| {
            content
                .lines()
                .filter_map(|line| {
                    let (left, right) = line.split_once('=')?;
                    (left.trim() == "region")
                        .then(|| right.trim().split_whitespace().next().unwrap_or_default().to_owned())
                })
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
        })
        .collect();
    for region in regions {
        if !locations.contains(&region) {
            locations.push(region);
        }
    }
    locations
}

fn litellm_url_field() -> FormField {
    string_field(FormStringField {
        key: "baseURL".into(),
        title: Some("LiteLLM proxy URL".into()),
        required: Some(true),
        r#type: tag::String,
        pattern: Some("^https?://\\S+$".into()),
        placeholder: Some("e.g. http://localhost:4000".into()),
        ..Default::default()
    })
}

fn litellm_preset() -> bool {
    // TS: config `baseURL` first, then `LITELLM_BASE_URL`/`LITELLM_PROXY_URL`.
    // The preview resolves the config half from the folded settings.
    let from_env = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty());
    resolve_root(from_env.as_deref()).is_some()
}

fn resolve_root(input: Option<&str>) -> Option<String> {
    resolve_rooted(input, "/v1")
}

fn resolve_rooted(input: Option<&str>, suffix: &str) -> Option<String> {
    let url = opencode_api_types::js::parse_url(input?.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let mut root = format!("{}://{}{}", url.scheme(), url.host_str()?, url.path());
    while root.ends_with('/') {
        root.pop();
    }
    if let Some(stripped) = root.strip_suffix(suffix) {
        root = stripped.to_owned();
    }
    Some(root)
}

fn kong_url_field() -> FormField {
    string_field(FormStringField {
        key: "baseURL".into(),
        title: Some("Kong route URL".into()),
        description: Some("The route's URL without /chat/completions".into()),
        required: Some(true),
        r#type: tag::String,
        format: Some(opencode_api_types::FormStringFieldFormat::Uri),
        placeholder: Some("e.g. https://kong.example.com/openai".into()),
        ..Default::default()
    })
}

fn portkey_url_field() -> FormField {
    string_field(FormStringField {
        key: "baseURL".into(),
        title: Some("Gateway URL, for a self-hosted Portkey gateway".into()),
        r#type: tag::String,
        pattern: Some("^https?://\\S+$".into()),
        placeholder: Some("https://api.portkey.ai/v1".into()),
        ..Default::default()
    })
}

fn snowflake_account_field() -> FormField {
    string_field(FormStringField {
        key: "account".into(),
        title: Some("Snowflake account".into()),
        required: Some(true),
        r#type: tag::String,
        placeholder: Some("myorg-myaccount".into()),
        ..Default::default()
    })
}

fn copilot_form() -> Vec<FormField> {
    vec![
        string_field(FormStringField {
            key: "deploymentType".into(),
            title: Some("Select GitHub deployment type".into()),
            required: Some(true),
            r#type: tag::String,
            options: Some(vec![
                FormOption {
                    value: "github.com".into(),
                    label: "GitHub.com".into(),
                    description: Some("Public".into()),
                },
                FormOption {
                    value: "enterprise".into(),
                    label: "GitHub Enterprise".into(),
                    description: Some("Data residency or self-hosted".into()),
                },
            ]),
            ..Default::default()
        }),
        string_field(FormStringField {
            key: "enterpriseUrl".into(),
            title: Some("Enter your GitHub Enterprise URL or domain".into()),
            required: Some(true),
            when: Some(vec![FormWhen {
                key: "deploymentType".into(),
                op: FormWhenOp::Eq,
                value: FormWhenValue::String("enterprise".into()),
            }]),
            r#type: tag::String,
            placeholder: Some("company.ghe.com or https://company.ghe.com".into()),
            ..Default::default()
        }),
    ]
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()))
}

#[derive(serde::Deserialize)]
struct ConnectInput {
    #[serde(default)]
    key: Option<String>,
    #[serde(default, rename = "methodID")]
    method_id: Option<String>,
    #[serde(default)]
    answer: Option<serde_json::Value>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

fn authorization_error(message: &str) -> error::Result<(StatusCode, Bytes)> {
    // TS handler `authorize`: AuthorizationError -> InvalidRequestError.
    let message = if message.trim().is_empty() { "Authentication failed" } else { message };
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: message.to_owned(),
            kind: Some("integration_authorization".into()),
            field: None,
        },
    )
}

async fn read_connect_input(body: Incoming) -> error::Result<Result<ConnectInput, (StatusCode, Bytes)>> {
    use http_body_util::BodyExt as _;
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return Ok(Err(json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?));
        }
    };
    match serde_json::from_slice::<ConnectInput>(&bytes) {
        Ok(input) => Ok(Ok(input)),
        Err(error) => Ok(Err(json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Invalid JSON payload: {error}"),
                kind: Some("Payload".into()),
                field: None,
            },
        )?)),
    }
}

fn answer_object(answer: &Option<serde_json::Value>) -> serde_json::Map<String, serde_json::Value> {
    match answer {
        Some(serde_json::Value::Object(map)) => map.clone(),
        _ => serde_json::Map::new(),
    }
}

/// TS `createCredential` label default: the integration's name, suffixed
/// ` 2`, ` 3`, ... until unused among that integration's saved credentials.
fn default_label(store_entries: &[CredentialEntry], integration_name: &str) -> String {
    let taken: std::collections::HashSet<&str> = store_entries.iter().map(|entry| entry.label.as_str()).collect();
    if !taken.contains(integration_name) {
        return integration_name.to_owned();
    }
    for n in 2.. {
        let candidate = format!("{integration_name} {n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!()
}

async fn create_connection_credential(
    bus: &super::event_bus::EventBus,
    store: &Store,
    integration: &IntegrationInfo,
    label: Option<String>,
    value: serde_json::Value,
) -> error::Result<(StatusCode, Bytes)> {
    let saved = store.credential_all().await.unwrap_or_default();
    let own: Vec<CredentialEntry> =
        saved.into_iter().filter(|entry| entry.integration_id.as_str() == integration.id.as_str()).collect();
    let label = label.unwrap_or_else(|| default_label(&own, &integration.name));
    let id = format!("cred_{}", opencode_api::id::ascending());
    let activated = store.credential_create(&id, integration.id.as_str(), &label, &value, true).await?;
    super::event_bus::publish_credential_updated(bus, integration.id.as_str(), &id);
    if activated {
        super::event_bus::publish_credential_switched(bus, integration.id.as_str(), Some(&id));
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// Typed `connect/key` core shared by the HTTP route and the plugin host
/// (`ctx.integration.connect.key`). `Err` carries the TS message texts.
pub(super) async fn connect_key_typed(
    id: &str,
    root: &str,
    key: Option<String>,
    answer: Option<serde_json::Value>,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<(), String> {
    let entries = super::startup::entries_for(root).await.unwrap_or_default();
    let Some(integration) = catalog(store, &entries, root).await.into_iter().find(|item| item.id.as_str() == id) else {
        // TS plugin-host `connect.key` dies with the opaque defect on an
        // unknown integration (verified); the HTTP route 404s first.
        return Err(format!("Key method not found: {id}"));
    };
    let Some(method) = integration.methods.iter().find(|method| method.tag() == "key") else {
        return Err(format!("Key method not found: {id}"));
    };
    let form = match method {
        IntegrationMethod::Key(key_method) => key_method.form.clone(),
        _ => None,
    };
    let answer_map = answer_object(&answer);
    if let Some(invalid) = answer_error(form.as_deref(), &answer_map, Some("Key")) {
        return Err(invalid);
    }
    let mut value = serde_json::json!({ "type": "key", "key": key.unwrap_or_default() });
    if !answer_map.is_empty() {
        value["metadata"] = serde_json::Value::Object(answer_map);
    }
    create_connection_credential(bus, store, &integration, label, value)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn connect_key(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match read_connect_input(body).await? {
        Ok(input) => input,
        Err(reply) => return Ok(reply),
    };
    match located(query, directory, store, "integration connect key").await? {
        Ok((_, root)) => {
            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
            let exists = catalog(store, &entries, &root).await.iter().any(|item| item.id.as_str() == id);
            if !exists {
                return not_found(id);
            }
            match connect_key_typed(id, &root, input.key, input.answer, input.label, store, bus).await {
                Ok(()) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
                Err(message) if message.starts_with("Key method not found") => {
                    super::unexpected("integration connect key", std::io::Error::other(message))
                }
                Err(message) if message.starts_with("Integration not found") => not_found(id),
                Err(message) => authorization_error(&message),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// Typed `connect/external` core shared by the HTTP route and the plugin
/// host (`ctx.integration.connect.external`).
pub(super) async fn connect_external_typed(
    id: &str,
    root: &str,
    method_id: &str,
    answer: Option<serde_json::Value>,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<(), String> {
    let entries = super::startup::entries_for(root).await.unwrap_or_default();
    let Some(integration) = catalog(store, &entries, root).await.into_iter().find(|item| item.id.as_str() == id) else {
        return Err(format!("Integration not found: {id}"));
    };
    let method = integration.methods.iter().find(|method| method.tag() == "external" && method.id() == Some(method_id));
    let Some(method) = method else {
        return Err(format!("External method not found: {method_id}"));
    };
    let form = match method {
        IntegrationMethod::External(external) => external.form.clone(),
        _ => None,
    };
    let answer_map = answer_object(&answer);
    if let Some(invalid) = answer_error(form.as_deref(), &answer_map, Some("External")) {
        return Err(invalid);
    }
    let mut value = serde_json::json!({ "type": "external", "methodID": method_id });
    if !answer_map.is_empty() {
        value["metadata"] = serde_json::Value::Object(answer_map);
    }
    create_connection_credential(bus, store, &integration, label, value)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn connect_external(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match read_connect_input(body).await? {
        Ok(input) => input,
        Err(reply) => return Ok(reply),
    };
    match located(query, directory, store, "integration connect external").await? {
        Ok((_, root)) => {
            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
            let exists = catalog(store, &entries, &root).await.iter().any(|item| item.id.as_str() == id);
            if !exists {
                return not_found(id);
            }
            match connect_external_typed(
                id,
                &root,
                input.method_id.as_deref().unwrap_or(""),
                input.answer,
                input.label,
                store,
                bus,
            )
            .await
            {
                Ok(()) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
                Err(message) if message.starts_with("Integration not found") => not_found(id),
                Err(message) => authorization_error(&message),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// TS `answerError` (`integration.ts`): with a form, validate fields then the
/// answer; without one, any named answer is rejected for key/external.
fn answer_error(
    form: Option<&[FormField]>,
    answer: &serde_json::Map<String, serde_json::Value>,
    method: Option<&str>,
) -> Option<String> {
    match form {
        Some(fields) => validate_fields(fields).or_else(|| validate_answer(fields, answer)),
        None => match method {
            Some(method) if !answer.is_empty() => Some(format!("{method} method does not accept a form answer")),
            _ => None,
        },
    }
}

fn validate_fields(fields: &[FormField]) -> Option<String> {
    if fields.is_empty() {
        return Some("Form must have at least one field".into());
    }
    let mut earlier: HashMap<String, &FormField> = HashMap::new();
    let mut keys: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for field in fields {
        if !keys.insert(field.key()) {
            return Some(format!("Duplicate form field key: {}", field.key()));
        }
        if field.tag() == "external" {
            continue;
        }
        if let Some(conditions) = field.when() {
            for condition in conditions {
                let Some(target) = earlier.get(condition.key.as_str()) else {
                    return Some(format!(
                        "Form field condition must reference an earlier field: {} -> {}",
                        field.key(),
                        condition.key
                    ));
                };
                if let Some(invalid) = validate_when(condition, target) {
                    return Some(format!("{}: {} -> {}", invalid, field.key(), condition.key));
                }
            }
        }
        earlier.insert(field.key().to_owned(), field);
    }
    None
}

fn validate_when(condition: &FormWhen, target: &FormField) -> Option<String> {
    let value = &condition.value;
    let is_bool = matches!(value, FormWhenValue::Bool(_));
    let is_number = matches!(value, FormWhenValue::Number(_));
    let is_string = matches!(value, FormWhenValue::String(_));
    match target.tag() {
        "boolean" => {
            if !is_bool {
                return Some("Form field condition value must be a boolean".into());
            }
            None
        }
        "number" | "integer" => {
            if !is_number {
                return Some("Form field condition value must be a number".into());
            }
            None
        }
        _ => {
            if !is_string {
                return Some("Form field condition value must be a string".into());
            }
            let closed = match target {
                FormField::Multiselect(field) => field.custom != Some(true),
                FormField::String(field) => field.options.is_some() && field.custom != Some(true),
                _ => false,
            };
            if closed {
                let wanted = match value {
                    FormWhenValue::String(text) => text.as_str(),
                    _ => "",
                };
                let options: &[FormOption] = match target {
                    FormField::Multiselect(field) => field.options.as_slice(),
                    FormField::String(field) => field.options.as_deref().unwrap_or(&[]),
                    _ => &[],
                };
                if !options.iter().any(|option| option.value == wanted) {
                    return Some("Form field condition value must be one of the field's options".into());
                }
            }
            None
        }
    }
}

fn validate_answer(fields: &[FormField], answer: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let known: std::collections::HashSet<&str> = fields.iter().map(|field| field.key()).collect();
    for key in answer.keys() {
        if !known.contains(key.as_str()) {
            return Some(format!("Unknown form field: {key}"));
        }
    }
    for field in fields {
        let value = answer.get(field.key());
        if field.tag() == "external" {
            if value != Some(&serde_json::Value::Bool(true)) {
                return Some(format!("External form field must be acknowledged: {}", field.key()));
            }
            continue;
        }
        let active = field.when().is_none_or(|conditions| {
            conditions.iter().all(|condition| {
                let hit = match answer.get(&condition.key) {
                    Some(serde_json::Value::Array(items)) => {
                        items.iter().any(|item| json_value_eq(item, &condition.value))
                    }
                    Some(item) => json_value_eq(item, &condition.value),
                    None => false,
                };
                if matches!(condition.op, FormWhenOp::Eq) { hit } else { !hit }
            })
        });
        let Some(value) = value else {
            if field.required() == Some(true) && active {
                return Some(format!("Missing required form field: {}", field.key()));
            }
            continue;
        };
        if !active {
            return Some(format!("Form field is not active: {}", field.key()));
        }
        if let Some(invalid) = validate_field(field, value) {
            return Some(invalid);
        }
    }
    None
}

fn json_value_eq(value: &serde_json::Value, expected: &FormWhenValue) -> bool {
    match (value, expected) {
        (serde_json::Value::String(text), FormWhenValue::String(wanted)) => text == wanted,
        (serde_json::Value::Bool(flag), FormWhenValue::Bool(wanted)) => flag == wanted,
        (serde_json::Value::Number(number), FormWhenValue::Number(wanted)) => number.as_f64() == Some(*wanted),
        _ => false,
    }
}

fn validate_field(field: &FormField, value: &serde_json::Value) -> Option<String> {
    let key = field.key();
    match field {
        FormField::String(form) => {
            let serde_json::Value::String(text) = value else {
                return Some(format!("Expected string for form field: {key}"));
            };
            if form.required == Some(true) && text.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if let Some(min) = form.min_length
                && (text.chars().count() as i64) < min
            {
                return Some(format!("Form field is too short: {key}"));
            }
            if let Some(max) = form.max_length
                && (text.chars().count() as i64) > max
            {
                return Some(format!("Form field is too long: {key}"));
            }
            if let Some(pattern) = &form.pattern
                && !regex_matches(pattern, text)
            {
                return Some(format!("Form field does not match pattern: {key}"));
            }
            match form.format {
                Some(opencode_api_types::FormStringFieldFormat::Email) => {
                    let valid = text.split('@').count() == 2
                        && text.split('@').nth(1).is_some_and(|host| host.contains('.') && !host.is_empty());
                    if !valid {
                        return Some(format!("Expected email for form field: {key}"));
                    }
                }
                Some(opencode_api_types::FormStringFieldFormat::Uri) => {
                    if opencode_api_types::js::parse_url(text).is_err() {
                        return Some(format!("Expected URI for form field: {key}"));
                    }
                }
                Some(opencode_api_types::FormStringFieldFormat::Date) => {
                    if !is_iso_date(text) {
                        return Some(format!("Expected date for form field: {key}"));
                    }
                }
                Some(opencode_api_types::FormStringFieldFormat::DateTime) => {
                    if text.is_empty() {
                        return Some(format!("Expected date-time for form field: {key}"));
                    }
                }
                _ => {}
            }
            if let Some(options) = &form.options
                && form.custom != Some(true)
                && !options.iter().any(|option| option.value == *text)
            {
                return Some(format!("Invalid option for form field: {key}"));
            }
            None
        }
        FormField::Number(_) | FormField::Integer(_) => {
            let Some(number) = value.as_f64().filter(|n| n.is_finite()) else {
                return Some(format!("Expected number for form field: {key}"));
            };
            if matches!(field, FormField::Integer(_)) && number.fract() != 0.0 {
                return Some(format!("Expected integer for form field: {key}"));
            }
            let bound = |value: &Option<opencode_api_types::SessionMessageShellExit>| match value {
                Some(opencode_api_types::SessionMessageShellExit::Number(n)) => Some(*n),
                _ => None,
            };
            let (minimum, maximum) = match field {
                FormField::Number(form) => (bound(&form.minimum), bound(&form.maximum)),
                FormField::Integer(form) => (bound(&form.minimum), bound(&form.maximum)),
                _ => (None, None),
            };
            if let Some(min) = minimum
                && number < min
            {
                return Some(format!("Form field is too small: {key}"));
            }
            if let Some(max) = maximum
                && number > max
            {
                return Some(format!("Form field is too large: {key}"));
            }
            None
        }
        FormField::Boolean(_) => {
            if !value.is_boolean() {
                return Some(format!("Expected boolean for form field: {key}"));
            }
            None
        }
        FormField::Multiselect(form) => {
            let Some(items) = value.as_array() else {
                return Some(format!("Expected string array for form field: {key}"));
            };
            let Some(strings): Option<Vec<&str>> = items.iter().map(|item| item.as_str()).collect() else {
                return Some(format!("Expected string array for form field: {key}"));
            };
            if form.required == Some(true) && strings.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if let Some(min) = form.min_items
                && (strings.len() as i64) < min
            {
                return Some(format!("Too few selections for form field: {key}"));
            }
            if let Some(max) = form.max_items
                && (strings.len() as i64) > max
            {
                return Some(format!("Too many selections for form field: {key}"));
            }
            if form.custom != Some(true)
                && strings.iter().any(|item| !form.options.iter().any(|option| option.value == *item))
            {
                return Some(format!("Invalid option for form field: {key}"));
            }
            None
        }
        _ => None,
    }
}

fn is_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.get(4) == Some(&b'-')
        && bytes.get(7) == Some(&b'-')
        && text[..4].chars().all(|c| c.is_ascii_digit())
        && text[5..7].chars().all(|c| c.is_ascii_digit())
        && text[8..10].chars().all(|c| c.is_ascii_digit())
}

fn regex_matches(pattern: &str, text: &str) -> bool {
    // The preview has no regex engine on this path; patterns in builtin
    // forms are simple anchors/prefixes also checked by the TS-side tests.
    // Fall back to a literal contains check for the common shapes.
    let trimmed = pattern.trim_start_matches('^').trim_end_matches('$');
    if trimmed == "\\S" {
        return text.chars().any(|c| !c.is_whitespace());
    }
    if let Some(prefix) = trimmed.strip_suffix("\\S+") {
        // `?` quantifies the preceding char (`https?://` matches both
        // `http://` and `https://`): try both literal spellings.
        let mut variants = vec![prefix.replace('?', "")];
        if let Some(pos) = prefix.find('?')
            && pos > 0
        {
            let mut without = prefix.to_owned();
            without.remove(pos);
            without.remove(pos - 1);
            variants.push(without);
        }
        return variants.iter().any(|variant| {
            text.strip_prefix(variant.as_str())
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| !c.is_whitespace()))
        });
    }
    text.contains(trimmed)
}

// ---------------------------------------------------------------------------
// OAuth/command attempt lifecycle (TS `Integration.oauth`/`command`).
//
// Attempts live in process memory like TS's per-location refs (the preview
// serves one process). Expiry and terminal retention are applied lazily on
// access (TS scrubs every 30s; the observable states are the same). The one
// builtin `authorize` executed in Rust is opencode's device flow (the same
// HTTP calls TS makes); other oauth methods' authorize implementations
// (browser loopbacks, PKCE against third parties) are not executed — their
// connect still dies with the opaque 500 TS produces for a missing method,
// recorded as a limit in MAP. Command methods spawn their real process.
// ---------------------------------------------------------------------------

const ATTEMPT_LIFETIME_MS: i64 = 600_000;
const TERMINAL_RETENTION_MS: i64 = 60_000;
const OPENCODE_DEFAULT_SERVER: &str = "https://opencode.ai/console";
const OPENCODE_CLIENT_ID: &str = "opencode-cli";

#[derive(Clone, PartialEq)]
enum AttemptState {
    Pending,
    Complete,
    Failed(String),
    Expired,
}

struct OauthAttempt {
    integration_id: String,
    // Kept for parity with TS attempt records (settle reads label/method from
    // the task capture; the registry copy documents the attempt's origin).
    #[allow(dead_code)]
    method_id: String,
    #[allow(dead_code)]
    label: Option<String>,
    state: AttemptState,
    created: i64,
    expires: i64,
    remove_at: Option<i64>,
    completing: bool,
    settling: bool,
    mode_code: bool,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Unique bridge authorization key when a plugin owns authorize.
    plugin_key: Option<String>,
    /// Owning session captured at connect, independent of later registrations.
    plugin_owner: Option<std::sync::Arc<super::pluginexec::LoadedPlugin>>,
    /// The authorization accepts a pasted redirect (`submit` defined).
    has_submit: bool,
    /// Builtin Poe PKCE state for pasted-redirect completion.
    pkce: Option<std::sync::Arc<PkcePending>>,
}

struct PkcePending {
    verifier: String,
    redirect: String,
    state: String,
    sender: std::sync::Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<String, String>>>>>,
    kind: PkceKind,
}

#[derive(Clone)]
enum PkceKind {
    Poe,
    Snowflake {
        account: String,
    },
    Litellm {
        sign: LitellmSign,
    },
    Gitlab {
        instance_url: String,
        client_id: String,
    },
    Google {
        nonce: String,
        key: GoogleDpopKey,
        root: String,
    },
    ChatgptSharing {
        nonce: String,
        saved_id: Option<String>,
        root: String,
        sender: std::sync::Arc<
            tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<(String, Option<String>), String>>>>,
        >,
    },
    CodexBrowser,
}

#[derive(Clone)]
struct LitellmSign {
    base_url: String,
    client_id: String,
    token_endpoint: String,
    revocation_endpoint: String,
    resource: String,
    /// Discovery-only (not persisted in credential metadata, whose
    /// `SignIn` shape has no such field).
    authorization_endpoint: String,
    registration_endpoint: String,
    /// Persisted `teamName` (renewals keep it; exchanges may refresh
    /// it via `/team/info`).
    team_name: Option<String>,
}

/// A P-256 DPoP device key as a JWK (TS `OauthDPoP.Key`), persisted
/// in the credential metadata it signs for.
#[derive(Clone)]
struct GoogleDpopKey {
    x: String,
    y: String,
    d: String,
}

struct CommandAttemptState {
    integration_id: String,
    #[allow(dead_code)]
    label: Option<String>,
    state: AttemptState,
    message: String,
    created: i64,
    expires: i64,
    remove_at: Option<i64>,
    child: Option<std::sync::Arc<std::sync::Mutex<Option<tokio::process::Child>>>>,
}

fn oauth_attempts() -> &'static std::sync::Mutex<std::collections::HashMap<String, OauthAttempt>> {
    static ATTEMPTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, OauthAttempt>>> =
        std::sync::OnceLock::new();
    ATTEMPTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn command_attempts() -> &'static std::sync::Mutex<std::collections::HashMap<String, CommandAttemptState>> {
    static ATTEMPTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, CommandAttemptState>>> =
        std::sync::OnceLock::new();
    ATTEMPTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn now_ms() -> i64 {
    opencode_util::time::now_ms() as i64
}

fn scrub_oauth(now: i64) {
    let mut releases = Vec::new();
    let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
    guard.retain(|_, attempt| match &attempt.state {
        AttemptState::Pending => {
            if attempt.expires <= now && !attempt.settling {
                attempt.state = AttemptState::Expired;
                attempt.remove_at = Some(now + TERMINAL_RETENTION_MS);
                attempt.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                releases.push((attempt.plugin_owner.clone(), attempt.plugin_key.clone()));
            }
            true
        }
        _ => attempt.remove_at.is_none_or(|remove| remove > now),
    });
    drop(guard);
    for (owner, key) in releases {
        release_oauth_authorization(owner, key);
    }
}

fn scrub_command(now: i64) {
    let mut guard = command_attempts().lock().expect("command attempts poisoned");
    guard.retain(|_, attempt| match &attempt.state {
        AttemptState::Pending => {
            if attempt.expires <= now {
                attempt.state = AttemptState::Expired;
                attempt.remove_at = Some(now + TERMINAL_RETENTION_MS);
            }
            true
        }
        _ => attempt.remove_at.is_none_or(|remove| remove > now),
    });
}

fn attempt_time(created: i64, expires: i64) -> opencode_api_types::IntegrationAttemptTime {
    opencode_api_types::IntegrationAttemptTime { created: created as f64, expires: expires as f64 }
}

fn command_attempt_time(created: i64, expires: i64) -> opencode_api_types::IntegrationCommandAttemptStatusPendingTime {
    opencode_api_types::IntegrationCommandAttemptStatusPendingTime {
        created: opencode_api_types::SessionMessageShellExit::Number(created as f64),
        expires: opencode_api_types::SessionMessageShellExit::Number(expires as f64),
    }
}

async fn catalog_integration(id: &str, root: &str, store: &Store) -> Option<IntegrationInfo> {
    let entries = super::startup::entries_for(root).await.unwrap_or_default();
    catalog(store, &entries, &root).await.into_iter().find(|item| item.id.as_str() == id)
}

async fn http_json(
    method: &str,
    url: &str,
    body: Option<&serde_json::Value>,
    bearer: Option<&str>,
) -> Result<serde_json::Value, String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    if let Some(token) = bearer {
        headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    }
    let payload = body.map(|value| serde_json::to_string(value).unwrap_or_default());
    if payload.is_some() {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    let request = opencode_ai::transport::HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body: payload.map(Bytes::from),
    };
    let response = transport.send(request).await.map_err(|error| error.to_string())?;
    let status = response.status;
    let mut bytes = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
    }
    if status >= 400 {
        return Err(format!("HTTP {status}"));
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn normalize_server(input: &str) -> Result<String, String> {
    let parsed = opencode_api_types::js::parse_url(input.trim())
        .map_err(|error| format!("Invalid OpenCode server URL: {error}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("Invalid OpenCode server URL: expected HTTP(S)".into());
    }
    Ok(input.trim().trim_end_matches('/').to_owned())
}

struct DeviceGrant {
    device_code: String,
    user_code: String,
    verification_url: String,
    interval_secs: u64,
}

async fn opencode_device_authorize(answer: &serde_json::Map<String, serde_json::Value>) -> Result<DeviceGrant, String> {
    let server_raw = answer.get("server").and_then(|value| value.as_str()).unwrap_or(OPENCODE_DEFAULT_SERVER);
    let server = normalize_server(server_raw)?;
    let device = http_json(
        "POST",
        &format!("{server}/auth/device/code"),
        Some(&serde_json::json!({ "client_id": OPENCODE_CLIENT_ID, "supports_org_scope": true })),
        None,
    )
    .await
    .map_err(|error| format!("Device authorization failed: {error}"))?;
    let verification_raw = device.get("verification_uri_complete").and_then(|value| value.as_str()).unwrap_or_default();
    // TS: `new URL(verification_uri_complete, server + "/")`.
    let verification = match opencode_api_types::js::parse_url(verification_raw) {
        Ok(url) if url.scheme() == "http" || url.scheme() == "https" => url.to_string(),
        _ => {
            let base = format!("{server}/");
            match opencode_api_types::js::parse_url(&base) {
                Ok(url) => match url.join(verification_raw) {
                    Ok(joined) => joined.to_string(),
                    Err(error) => return Err(format!("Invalid device verification URL: {error}")),
                },
                Err(error) => return Err(format!("Invalid device verification URL: {error}")),
            }
        }
    };
    Ok(DeviceGrant {
        device_code: device.get("device_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        user_code: device.get("user_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        verification_url: verification,
        interval_secs: device.get("interval").and_then(|v| v.as_u64()).unwrap_or(5).max(1),
    })
}

async fn opencode_device_poll(
    server: String,
    grant: DeviceGrant,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    let mut wait = grant.interval_secs;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let result = http_json(
            "POST",
            &format!("{server}/auth/device/token"),
            Some(&serde_json::json!({
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
                "device_code": grant.device_code,
                "client_id": OPENCODE_CLIENT_ID,
            })),
            None,
        )
        .await;
        let result = match result {
            Ok(value) => value,
            Err(error) => return Err(error),
        };
        if result.get("access_token").is_some() {
            let access = result.get("access_token").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
            let refresh = result.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
            let expires_in = result.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600);
            let org_id = result.get("org_id").and_then(|v| v.as_str()).map(ToOwned::to_owned);
            let user = http_json("GET", &format!("{server}/api/user"), None, Some(&access)).await?;
            let orgs = http_json("GET", &format!("{server}/api/orgs"), None, Some(&access)).await.unwrap_or_default();
            let mut sorted: Vec<serde_json::Value> = orgs.as_array().cloned().unwrap_or_default();
            sorted.sort_by(|a, b| {
                a.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase()
                    .cmp(&b.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase())
            });
            let org = match &org_id {
                Some(wanted) => {
                    sorted.iter().find(|item| item.get("id").and_then(|v| v.as_str()) == Some(wanted.as_str()))
                }
                None => sorted.first(),
            };
            if org_id.is_some() && org.is_none() {
                return Err(format!("OpenCode organization not found: {}", org_id.as_deref().unwrap_or_default()));
            }
            let mut metadata = serde_json::json!({
                "server": server,
                "accountID": user.get("id").cloned().unwrap_or(serde_json::Value::Null),
                "email": user.get("email").cloned().unwrap_or(serde_json::Value::Null),
            });
            if let Some(org) = org {
                metadata["orgID"] = org.get("id").cloned().unwrap_or(serde_json::Value::Null);
                metadata["orgName"] = org.get("name").cloned().unwrap_or(serde_json::Value::Null);
            }
            return Ok(serde_json::json!({
                "type": "oauth",
                "methodID": "device",
                "access": access,
                "refresh": refresh,
                "expires": now_ms() + expires_in * 1000,
                "metadata": metadata,
            }));
        }
        match result.get("error").and_then(|v| v.as_str()) {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                wait += 5;
                continue;
            }
            Some(error) => return Err(format!("Device authorization failed: {error}")),
            None => return Err("Device authorization failed: unknown".into()),
        }
    }
}

const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const XAI_DEFAULT_ISSUER: &str = "https://auth.x.ai/oauth2";
const XAI_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const XAI_DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const XAI_POLLING_MARGIN_MS: u64 = 3000;

fn xai_issuer() -> String {
    // TS hardcodes the issuer; the env seam exists only so probes can
    // point the same code at a local mock issuer.
    std::env::var("OPENCODE_XAI_OAUTH_ISSUER")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| XAI_DEFAULT_ISSUER.to_owned())
}

fn oauth_user_agent() -> String {
    // TS `App.useragent(app)` = `opencode/<channel>/<version>/<name>`; the
    // server build reports name `cli` and channel `local`.
    format!("opencode/local/{}/cli", crate::help::VERSION)
}

async fn http_form_json(url: &str, params: &[(&str, &str)]) -> Result<(u16, serde_json::Value), String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("content-type".to_owned(), "application/x-www-form-urlencoded".to_owned());
    headers.insert("user-agent".to_owned(), oauth_user_agent());
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter().copied()).finish();
    let request = opencode_ai::transport::HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(Bytes::from(body)),
    };
    let response = transport.send(request).await.map_err(|error| error.to_string())?;
    let status = response.status;
    let mut bytes = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
    }
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    Ok((status, value))
}

fn positive_seconds(value: Option<i64>, fallback: i64) -> i64 {
    value.filter(|seconds| *seconds > 0).unwrap_or(fallback)
}

struct XaiDevice {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: Option<i64>,
    interval: Option<i64>,
}

async fn xai_device_authorize() -> Result<XaiDevice, String> {
    let issuer = xai_issuer();
    let (status, value) = http_form_json(
        &format!("{issuer}/device/code"),
        &[("client_id", XAI_CLIENT_ID), ("scope", XAI_SCOPE), ("referrer", "opencode")],
    )
    .await
    .map_err(|error| error.to_string())?;
    if status >= 400 {
        let detail = value.get("error_description").and_then(|v| v.as_str()).unwrap_or("");
        return Err(if detail.is_empty() {
            format!("xAI request failed ({status})")
        } else {
            format!("xAI request failed ({status}): {detail}")
        });
    }
    Ok(XaiDevice {
        device_code: value.get("device_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        user_code: value.get("user_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        verification_uri: value.get("verification_uri").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        verification_uri_complete: value
            .get("verification_uri_complete")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
        expires_in: value.get("expires_in").and_then(|v| v.as_i64()),
        interval: value.get("interval").and_then(|v| v.as_i64()),
    })
}

fn xai_token_expiration(tokens: &serde_json::Value) -> i64 {
    if let Some(expires_in) = tokens.get("expires_in").and_then(|v| v.as_i64()).filter(|v| *v > 0) {
        return now_ms() + expires_in * 1000;
    }
    let access = tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    if let Some(payload) = access.split('.').nth(1) {
        use base64::Engine as _;
        if let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload)
            && let Ok(claims) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(exp) = claims.get("exp").and_then(|v| v.as_i64())
        {
            return exp * 1000;
        }
    }
    now_ms() + 3600 * 1000
}

fn xai_credential(tokens: &serde_json::Value) -> Result<serde_json::Value, String> {
    let refresh = tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default();
    if refresh.is_empty() {
        return Err("xAI token response is missing refresh_token".into());
    }
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "device",
        "refresh": refresh,
        "access": tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "expires": xai_token_expiration(tokens),
    }))
}

async fn xai_device_poll(
    device: XaiDevice,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    let issuer = xai_issuer();
    let expires_at = now_ms() + positive_seconds(device.expires_in, 300) * 1000;
    let mut interval_ms = (positive_seconds(device.interval, 5) * 1000).max(1000) as u64;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        if now_ms() >= expires_at {
            return Err("xAI device authorization timed out".into());
        }
        let (status, value) = http_form_json(
            &format!("{issuer}/token"),
            &[
                ("grant_type", XAI_DEVICE_GRANT),
                ("client_id", XAI_CLIENT_ID),
                ("device_code", device.device_code.as_str()),
            ],
        )
        .await?;
        if status < 400 {
            return xai_credential(&value);
        }
        match value.get("error").and_then(|v| v.as_str()) {
            Some("authorization_pending") => {
                tokio::time::sleep(std::time::Duration::from_millis(interval_ms + XAI_POLLING_MARGIN_MS)).await;
            }
            Some("slow_down") => {
                interval_ms += 5000;
                tokio::time::sleep(std::time::Duration::from_millis(interval_ms + XAI_POLLING_MARGIN_MS)).await;
            }
            Some("access_denied") | Some("authorization_denied") => {
                return Err("xAI device authorization was denied".into());
            }
            Some("expired_token") => {
                return Err("xAI device code expired - please re-run login".into());
            }
            _ => {
                let detail = value
                    .get("error_description")
                    .and_then(|v| v.as_str())
                    .or_else(|| value.get("error").and_then(|v| v.as_str()))
                    .unwrap_or_default();
                return Err(if detail.is_empty() {
                    format!("xAI device token exchange failed ({status})")
                } else {
                    format!("xAI device token exchange failed ({status}): {detail}")
                });
            }
        }
    }
}

async fn http_json_status(
    method: &str,
    url: &str,
    body: Option<&serde_json::Value>,
    headers: &[(&str, String)],
) -> Result<(u16, serde_json::Value), String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let mut map = std::collections::BTreeMap::new();
    map.insert("accept".to_owned(), "application/json".to_owned());
    map.insert("user-agent".to_owned(), oauth_user_agent());
    for (name, value) in headers {
        map.insert((*name).to_owned(), value.clone());
    }
    let payload = body.map(|value| serde_json::to_string(value).unwrap_or_default());
    if payload.is_some() {
        map.insert("content-type".to_owned(), "application/json".to_owned());
    }
    let request = opencode_ai::transport::HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers: map,
        body: payload.map(Bytes::from),
    };
    let response = transport.send(request).await.map_err(|error| error.to_string())?;
    let status = response.status;
    let mut bytes = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
    }
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    Ok((status, value))
}

const COPILOT_CLIENT_ID: &str = "Ov23li8tweQw6odWQebz";
const COPILOT_USER_API_VERSION: &str = "2025-04-01";
const COPILOT_POLLING_MARGIN_MS: u64 = 3000;

fn copilot_normalize_domain(input: &str) -> String {
    let stripped = input.strip_prefix("https://").or_else(|| input.strip_prefix("http://")).unwrap_or(input);
    stripped.strip_suffix('/').unwrap_or(stripped).to_owned()
}

struct CopilotDevice {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval_secs: i64,
    enterprise: bool,
    domain: String,
}

fn copilot_base(domain: &str, enterprise: bool) -> String {
    // Probe seam: TS derives https URLs from the domain; the env override
    // lets probes point the same code at a local mock issuer.
    if let Ok(base) = std::env::var("OPENCODE_GITHUB_COPILOT_BASE") {
        let base = base.trim().trim_end_matches('/').to_owned();
        if !base.is_empty() {
            return base;
        }
    }
    if enterprise { format!("https://{domain}") } else { "https://github.com".to_owned() }
}

fn copilot_user_url(domain: &str, enterprise: bool) -> String {
    if let Ok(base) = std::env::var("OPENCODE_GITHUB_COPILOT_BASE") {
        let base = base.trim().trim_end_matches('/').to_owned();
        if !base.is_empty() {
            return format!("{base}/copilot_internal/user");
        }
    }
    if enterprise {
        format!("https://api.{domain}/copilot_internal/user")
    } else {
        "https://api.github.com/copilot_internal/user".to_owned()
    }
}

async fn copilot_device_authorize(
    answer: &serde_json::Map<String, serde_json::Value>,
) -> Result<CopilotDevice, String> {
    let enterprise = answer.get("deploymentType").and_then(|v| v.as_str()) == Some("enterprise");
    let enterprise_url = answer.get("enterpriseUrl").and_then(|v| v.as_str());
    if enterprise && enterprise_url.is_none_or(|url| url.is_empty()) {
        return Err("Enterprise URL is required".into());
    }
    let domain =
        if enterprise { copilot_normalize_domain(enterprise_url.unwrap_or_default()) } else { "github.com".to_owned() };
    let base = copilot_base(&domain, enterprise);
    let (status, value) = http_json_status(
        "POST",
        &format!("{base}/login/device/code"),
        Some(&serde_json::json!({ "client_id": COPILOT_CLIENT_ID, "scope": "read:user" })),
        &[],
    )
    .await?;
    if status >= 400 {
        return Err(format!("Request failed: {status}"));
    }
    Ok(CopilotDevice {
        device_code: value.get("device_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        user_code: value.get("user_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        verification_uri: value.get("verification_uri").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        interval_secs: value.get("interval").and_then(|v| v.as_i64()).unwrap_or(5).max(1),
        enterprise,
        domain,
    })
}

fn copilot_entitlement_error(user: &serde_json::Value) -> Option<String> {
    if user.get("chat_enabled").and_then(|v| v.as_bool()) == Some(false) {
        if user.get("can_signup_for_limited").and_then(|v| v.as_bool()) == Some(true) {
            return Some(
                "This GitHub account is not signed up for GitHub Copilot. Sign up for Copilot Free at https://github.com/features/copilot/plans and connect again."
                    .into(),
            );
        }
        return Some(
            "This GitHub account does not have GitHub Copilot access. It needs an active Copilot subscription or a seat assigned by an organization."
                .into(),
        );
    }
    None
}

async fn copilot_device_poll(
    device: CopilotDevice,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    let base = copilot_base(&device.domain, device.enterprise);
    let mut wait_ms = (device.interval_secs * 1000) as u64;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let (status, value) = http_json_status(
            "POST",
            &format!("{base}/login/oauth/access_token"),
            Some(&serde_json::json!({
                "client_id": COPILOT_CLIENT_ID,
                "device_code": device.device_code,
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            })),
            &[],
        )
        .await?;
        if status >= 400 {
            return Err(format!("Request failed: {status}"));
        }
        if let Some(access) = value.get("access_token").and_then(|v| v.as_str()) {
            let user_url = copilot_user_url(&device.domain, device.enterprise);
            let user = http_json_status(
                "GET",
                &user_url,
                None,
                &[
                    ("authorization", format!("Bearer {access}")),
                    ("x-github-api-version", COPILOT_USER_API_VERSION.to_owned()),
                ],
            )
            .await
            .ok()
            .filter(|(status, _)| *status < 400)
            .map(|(_, value)| value);
            if let Some(user) = &user
                && let Some(denied) = copilot_entitlement_error(user)
            {
                return Err(denied);
            }
            let api_endpoint = user
                .as_ref()
                .and_then(|u| u.get("endpoints"))
                .and_then(|e| e.get("api"))
                .and_then(|v| v.as_str())
                .map(|endpoint| endpoint.trim_end_matches('/').to_owned());
            let mut credential = serde_json::json!({
                "type": "oauth",
                "methodID": "device",
                "refresh": access,
                "access": access,
                "expires": 0,
            });
            if device.enterprise || api_endpoint.is_some() {
                let mut metadata = serde_json::Map::new();
                if device.enterprise {
                    metadata.insert("enterpriseUrl".to_owned(), serde_json::json!(device.domain));
                }
                if let Some(endpoint) = api_endpoint {
                    metadata.insert("apiEndpoint".to_owned(), serde_json::json!(endpoint));
                }
                credential["metadata"] = serde_json::Value::Object(metadata);
            }
            return Ok(credential);
        }
        match value.get("error").and_then(|v| v.as_str()) {
            Some("authorization_pending") => {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms + COPILOT_POLLING_MARGIN_MS)).await;
            }
            Some("slow_down") => {
                let next = value
                    .get("interval")
                    .and_then(|v| v.as_i64())
                    .filter(|interval| *interval > 0)
                    .map(|interval| (interval * 1000) as u64)
                    .unwrap_or(wait_ms + 5000);
                wait_ms = next;
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms + COPILOT_POLLING_MARGIN_MS)).await;
            }
            Some(error) => return Err(format!("Device authorization failed: {error}")),
            None => return Err("Device authorization failed".into()),
        }
    }
}

const DO_CLIENT_ID: &str = "b1a6c5158156caac821fd1b30253ca8acb52454a48fa744420e41889cb589f82";
const DO_AUTHORIZE_ENDPOINT: &str = "https://cloud.digitalocean.com/v1/oauth/authorize";
const DO_CALLBACK_PORT: u16 = 1456;
const DO_CALLBACK_PATH: &str = "/auth/callback";
const DO_TOKEN_PATH: &str = "/auth/token";

fn oauth_random_state() -> String {
    use base64::Engine as _;
    use ring::rand::{SecureRandom as _, SystemRandom};
    let mut bytes = [0u8; 32];
    let _ = SystemRandom::new().fill(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn oauth_escape_html(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn oauth_script_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned()).replace('<', "\\u003c")
}

/// Port of TS `OauthCallbackPage.bootstrap` (packages/core/src/oauth/page.ts):
/// the pending page served on the loopback callback whose script relays the
/// URL fragment (implicit grant) back to the token path.
const WORDMARK: &str = "<svg class=\"wordmark\" xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 234 42\" fill=\"none\" aria-label=\"OpenCode\" role=\"img\">\n        <path d=\"M18 30H6V18H18V30Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M18 12H6V30H18V12ZM24 36H0V6H24V36Z\" fill=\"var(--oc-icon-base)\" />\n        <path d=\"M48 30H36V18H48V30Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M36 30H48V12H36V30ZM54 36H36V42H30V6H54V36Z\" fill=\"var(--oc-icon-base)\" />\n        <path d=\"M84 24V30H66V24H84Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M84 24H66V30H84V36H60V6H84V24ZM66 18H78V12H66V18Z\" fill=\"var(--oc-icon-base)\" />\n        <path d=\"M108 36H96V18H108V36Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M108 12H96V36H90V6H108V12ZM114 36H108V12H114V36Z\" fill=\"var(--oc-icon-base)\" />\n        <path d=\"M144 30H126V18H144V30Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M144 12H126V30H144V36H120V6H144V12Z\" fill=\"var(--oc-icon-strong)\" />\n        <path d=\"M168 30H156V18H168V30Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M168 12H156V30H168V12ZM174 36H150V6H174V36Z\" fill=\"var(--oc-icon-strong)\" />\n        <path d=\"M198 30H186V18H198V30Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M198 12H186V30H198V12ZM204 36H180V6H198V0H204V36Z\" fill=\"var(--oc-icon-strong)\" />\n        <path d=\"M234 24V30H216V24H234Z\" fill=\"var(--oc-icon-weak)\" />\n        <path d=\"M216 12V18H228V12H216ZM234 24H216V30H234V36H210V6H234V24Z\" fill=\"var(--oc-icon-strong)\" />\n      </svg>";
const ICON_SPINNER: &str = "<svg class=\"spinner\" viewBox=\"0 0 24 24\" width=\"30\" height=\"30\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\"><circle cx=\"12\" cy=\"12\" r=\"9\" opacity=\"0.2\" /><path d=\"M21 12a9 9 0 0 0-9-9\" /></svg>";
const ICON_CHECK: &str = "<svg viewBox=\"0 0 24 24\" width=\"30\" height=\"30\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><circle cx=\"12\" cy=\"12\" r=\"9\" /><path d=\"m8.5 12.5 2.4 2.4 4.6-5.4\" /></svg>";
const ICON_CROSS: &str = "<svg viewBox=\"0 0 24 24\" width=\"30\" height=\"30\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><circle cx=\"12\" cy=\"12\" r=\"9\" /><path d=\"m9 9 6 6m0-6-6 6\" /></svg>";
const ICON_DASH: &str = "<svg viewBox=\"0 0 24 24\" width=\"30\" height=\"30\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\"><circle cx=\"12\" cy=\"12\" r=\"9\" /><path d=\"M8.5 12h7\" /></svg>";

fn oauth_bootstrap_page(provider: &str, token_path: &str) -> String {
    const LIGHT_VARS: &str = "\n    --oc-bg: #f8f8f8;\n    --oc-card: #fcfcfc;\n    --oc-text-strong: #171717;\n    --oc-text-base: #6f6f6f;\n    --oc-text-weak: #8f8f8f;\n    --oc-border-weak: #e5e5e5;\n    --oc-icon-strong: #171717;\n    --oc-icon-base: #8f8f8f;\n    --oc-icon-weak: #dbdbdb;\n    --oc-success: #2dba26;\n    --oc-error: #ed4831;\n    --oc-detail-bg: #fff8f6;\n    --oc-detail-border: #fdc3b7;\n    --oc-shadow: 0 16px 48px -6px rgba(0,0,0,.10), 0 6px 12px -2px rgba(0,0,0,.05), 0 1px 2px rgba(0,0,0,.06);";
    const DARK_VARS: &str = "\n    --oc-bg: #101010;\n    --oc-card: #161616;\n    --oc-text-strong: rgba(255,255,255,.936);\n    --oc-text-base: rgba(255,255,255,.618);\n    --oc-text-weak: rgba(255,255,255,.422);\n    --oc-border-weak: #282828;\n    --oc-icon-strong: #ededed;\n    --oc-icon-base: #7e7e7e;\n    --oc-icon-weak: #343434;\n    --oc-success: #12c905;\n    --oc-error: #fc533a;\n    --oc-detail-bg: #28110c;\n    --oc-detail-border: #6a1206;\n    --oc-shadow: 0 16px 48px -6px rgba(0,0,0,.55), 0 6px 12px -2px rgba(0,0,0,.35), 0 1px 2px rgba(0,0,0,.4);";
    let styles = format!(
        "\n  :root {{ color-scheme: light dark;{LIGHT_VARS}\n    --oc-font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif;\n    --oc-font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, \"Liberation Mono\", \"Courier New\", monospace;\n  }}\n  @media (prefers-color-scheme: dark) {{ :root:not([data-theme=\"light\"]) {{{DARK_VARS} }} }}\n  :root[data-theme=\"dark\"] {{{DARK_VARS} }}\n  :root[data-theme=\"light\"] {{{LIGHT_VARS} }}\n\n  * {{ box-sizing: border-box; }}\n  html, body {{ margin: 0; height: 100%; }}\n  body {{\n    min-height: 100vh;\n    display: grid;\n    place-items: center;\n    padding: 24px;\n    background: var(--oc-bg);\n    color: var(--oc-text-base);\n    font-family: var(--oc-font-sans);\n    line-height: 1.5;\n    -webkit-font-smoothing: antialiased;\n    text-rendering: optimizeLegibility;\n  }}\n  .card {{\n    width: min(100%, 28rem);\n    padding: 2.25rem 2rem 1.75rem;\n    background: var(--oc-card);\n    border: 1px solid var(--oc-border-weak);\n    border-radius: 14px;\n    box-shadow: var(--oc-shadow);\n    text-align: center;\n  }}\n  .brand {{ display: flex; justify-content: center; margin-bottom: 1.75rem; }}\n  .brand svg {{ height: 19px; width: auto; }}\n  .status {{ display: flex; justify-content: center; margin-bottom: 1.125rem; }}\n  .icon {{ display: none; line-height: 0; }}\n  .icon svg {{ display: block; }}\n  .card[data-status=\"pending\"] .icon-pending,\n  .card[data-status=\"success\"] .icon-success,\n  .card[data-status=\"error\"] .icon-error,\n  .card[data-status=\"cancelled\"] .icon-cancelled {{ display: block; }}\n  .icon-success {{ color: var(--oc-success); }}\n  .icon-error {{ color: var(--oc-error); }}\n  .icon-pending {{ color: var(--oc-text-weak); }}\n  .icon-cancelled {{ color: var(--oc-icon-base); }}\n  .headline {{ margin: 0; font-size: 1.1875rem; font-weight: 500; line-height: 1.3; letter-spacing: -0.012em; color: var(--oc-text-strong); }}\n  .message {{ margin: 0.5rem 0 0; font-size: 0.9375rem; color: var(--oc-text-base); }}\n  .detail {{\n    margin: 1.25rem 0 0;\n    padding: 0.75rem 0.875rem;\n    text-align: left;\n    font-family: var(--oc-font-mono);\n    font-size: 0.8125rem;\n    line-height: 1.55;\n    color: var(--oc-text-strong);\n    background: var(--oc-detail-bg);\n    border: 1px solid var(--oc-detail-border);\n    border-radius: 8px;\n    white-space: pre-wrap;\n    word-break: break-word;\n    max-height: 9.5rem;\n    overflow: auto;\n  }}\n  .detail[hidden] {{ display: none; }}\n  .footnote {{ margin: 1.5rem 0 0; font-size: 0.8125rem; color: var(--oc-text-weak); }}\n  .spinner {{ animation: oc-spin 0.8s linear infinite; transform-origin: center; }}\n  @keyframes oc-spin {{ to {{ transform: rotate(360deg); }} }}\n"
    );
    let mut script = String::new();
    script.push_str(&format!("var PROVIDER={};\n", oauth_script_string(provider)));
    script.push_str(&format!(
        "var TOKEN_URL=new URL({},window.location.origin).href;\n",
        oauth_script_string(token_path)
    ));
    script.push_str(
        "(function(){\n  var card=document.getElementById(\"oc-card\"),headline=document.getElementById(\"oc-headline\"),message=document.getElementById(\"oc-message\"),detail=document.getElementById(\"oc-detail\"),footnote=document.getElementById(\"oc-footnote\");\n  function fail(text){card.dataset.status=\"error\";headline.textContent=\"Authorization failed\";message.textContent=PROVIDER?(\"OpenCode couldn't finish connecting to \"+PROVIDER+\".\"):\"OpenCode couldn't complete authorization.\";if(text){detail.textContent=text;detail.hidden=false}footnote.textContent=\"Close this window and try again from OpenCode.\"}\n  function ok(){card.dataset.status=\"success\";headline.textContent=\"Authorization successful\";message.textContent=PROVIDER?(\"OpenCode is now connected to \"+PROVIDER+\".\"):\"OpenCode is now authorized.\";detail.hidden=true;footnote.textContent=\"You can close this window.\";setTimeout(function(){try{window.close()}catch(e){}},2500)}\n  try{\n    var hash=new URLSearchParams((window.location.hash||\"\").slice(1));\n    var search=new URLSearchParams(window.location.search||\"\");\n    var err=hash.get(\"error\")||search.get(\"error\");\n    var errDescription=hash.get(\"error_description\")||search.get(\"error_description\");\n    var body=err?{error:err,error_description:errDescription||\"\"}:{access_token:hash.get(\"access_token\")||\"\",expires_in:hash.get(\"expires_in\")||\"0\",state:hash.get(\"state\")||\"\"};\n    fetch(TOKEN_URL,{method:\"POST\",headers:{\"Content-Type\":\"application/json\"},body:JSON.stringify(body)}).then(function(res){\n      if(!res.ok)return res.text().catch(function(){return\"\"}).then(function(t){throw new Error(t||(\"callback failed (\"+res.status+\")\"))});\n      if(err){fail(errDescription||err);return}\n      ok();\n    }).catch(function(e){fail(String(e&&e.message?e.message:e))});\n  }catch(e){fail(String(e&&e.message?e.message:e))}\n})()",
    );
    let mut body = String::new();
    body.push_str(
        "<main class=\"card\" id=\"oc-card\" data-status=\"pending\" role=\"status\" aria-live=\"polite\">\n",
    );
    body.push_str(&format!("      <div class=\"brand\">{WORDMARK}</div>\n"));
    body.push_str(&format!("      <div class=\"status\" aria-hidden=\"true\">\n        <span class=\"icon icon-pending\">{ICON_SPINNER}</span>\n        <span class=\"icon icon-success\">{ICON_CHECK}</span>\n        <span class=\"icon icon-error\">{ICON_CROSS}</span>\n        <span class=\"icon icon-cancelled\">{ICON_DASH}</span>\n      </div>\n"));
    body.push_str("      <h1 class=\"headline\" id=\"oc-headline\">Finishing sign-in</h1>\n");
    body.push_str(&format!(
        "      <p class=\"message\" id=\"oc-message\">Completing your {} authorization.</p>\n",
        oauth_escape_html(provider)
    ));
    body.push_str("      <pre class=\"detail\" id=\"oc-detail\" hidden></pre>\n");
    body.push_str(
        "      <p class=\"footnote\" id=\"oc-footnote\">You can close this window once sign-in finishes.</p>\n",
    );
    body.push_str("    </main>");
    format!(
        "<!doctype html>\n<html lang=\"en\">\n  <head>\n    <meta charset=\"utf-8\" />\n    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />\n    <meta name=\"robots\" content=\"noindex\" />\n    <title>Finishing sign-in · OpenCode</title>\n    <style>{styles}</style>\n  </head>\n  <body>\n    {body}\n    <script>{script}</script>\n  </body>\n</html>"
    )
}

struct DigitalOceanFlow {
    url: String,
    instructions: String,
    receiver: tokio::sync::oneshot::Receiver<Result<serde_json::Value, String>>,
    server: tokio::task::AbortHandle,
}

async fn digitalocean_authorize() -> Result<DigitalOceanFlow, String> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let state = oauth_random_state();
    let port = std::env::var("OPENCODE_DIGITALOCEAN_CALLBACK_PORT")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(DO_CALLBACK_PORT);
    let listener = match tokio::net::TcpListener::bind(("localhost", port)).await {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            return Err(format!(
                "DigitalOcean login needs local port {port}, but it is already in use. Stop the process using that port and try again."
            ));
        }
        Err(error) => return Err(error.to_string()),
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let expected_state = state.clone();
    let server = tokio::spawn(async move {
        let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = sender.clone();
            let expected_state = expected_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let path = target.split('?').next().unwrap_or_default().to_owned();
                let mut content_length = 0usize;
                for line in lines {
                    if let Some((name, value)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = buf[header_end..].to_vec();
                while body.len() < content_length {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&chunk[..n]),
                    }
                }
                body.truncate(content_length);
                let respond = |socket: &mut tokio::net::TcpStream, status: u16, ctype: &str, payload: &[u8]| {
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        _ => "Not Found",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = socket.try_write(head.as_bytes());
                    let _ = socket.try_write(payload);
                };
                if method == "GET" && path == DO_CALLBACK_PATH {
                    let page = oauth_bootstrap_page("DigitalOcean", DO_TOKEN_PATH);
                    respond(&mut socket, 200, "text/html", page.as_bytes());
                    return;
                }
                if method == "POST" && path == DO_TOKEN_PATH {
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    let error_field = value
                        .get("error_description")
                        .and_then(|v| v.as_str())
                        .or_else(|| value.get("error").and_then(|v| v.as_str()))
                        .unwrap_or_default()
                        .to_owned();
                    let access = value.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
                    let callback_state = value.get("state").and_then(|v| v.as_str()).unwrap_or_default();
                    let outcome: Result<serde_json::Value, String> = if !error_field.is_empty() {
                        Err(error_field.clone())
                    } else if access.is_empty() {
                        Err("Missing access token".into())
                    } else if callback_state != expected_state {
                        Err("Invalid OAuth state".into())
                    } else {
                        let expires_in = value
                            .get("expires_in")
                            .and_then(|v| v.as_str())
                            .and_then(|raw| raw.parse::<i64>().ok())
                            .filter(|seconds| *seconds > 0)
                            .unwrap_or(60 * 60 * 24 * 30);
                        Ok(serde_json::json!({
                            "type": "oauth",
                            "methodID": "browser",
                            "access": access,
                            "refresh": "",
                            "expires": now_ms() + expires_in * 1000,
                        }))
                    };
                    let message = match &outcome {
                        Ok(_) => serde_json::json!({ "ok": true }).to_string(),
                        Err(message) => serde_json::json!({ "error": message }).to_string(),
                    };
                    let status = if outcome.is_ok() { 200 } else { 400 };
                    respond(&mut socket, status, "application/json", message.as_bytes());
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(outcome);
                    }
                    return;
                }
                respond(&mut socket, 404, "text/plain", b"Not found");
            });
        }
    });
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "token")
        .append_pair("client_id", DO_CLIENT_ID)
        .append_pair("redirect_uri", &format!("http://localhost:{port}{DO_CALLBACK_PATH}"))
        .append_pair("scope", "genai:read inference:query")
        .append_pair("state", &state)
        .finish();
    Ok(DigitalOceanFlow {
        url: format!("{DO_AUTHORIZE_ENDPOINT}?{query}"),
        instructions: "Complete authorization in your browser. This window will close automatically.".into(),
        receiver,
        server: server.abort_handle(),
    })
}

async fn digitalocean_poll(
    flow: DigitalOceanFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    let DigitalOceanFlow { receiver, server, .. } = flow;
    let mut receiver = receiver;
    loop {
        tokio::select! {
            result = &mut receiver => {
                server.abort();
                return match result {
                    Ok(outcome) => outcome,
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

const POE_CLIENT_ID: &str = "client_728290227fc048cc9262091a1ea197ea";
const POE_ISSUER: &str = "https://poe.com";
const POE_MAX_EXPIRY_MS: i64 = 8_640_000_000_000_000;
const POE_CALLBACK_PATH: &str = "/callback";

fn poe_token_url() -> String {
    // Probe seam mirroring the other builtin issuers; TS hardcodes the URL.
    std::env::var("OPENCODE_POE_TOKEN_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://api.poe.com/token".to_owned())
}

/// TS `OauthCallbackPage` success/error/cancelled documents (page.ts),
/// reusing the bootstrap page's shell constants verbatim.
fn oauth_callback_page(kind: &str, provider: &str, detail: Option<&str>) -> String {
    let (title, headline, message, footnote, status, script): (&str, &str, String, &str, &str, Option<String>) =
        match kind {
            "success" => (
                "Authorization successful",
                "Authorization successful",
                if provider.is_empty() {
                    "OpenCode is now authorized.".to_owned()
                } else {
                    format!("OpenCode is now connected to {}.", oauth_escape_html(provider))
                },
                "You can close this window.",
                "success",
                Some("setTimeout(function(){try{window.close()}catch(e){}},2500)".to_owned()),
            ),
            "cancelled" => (
                "Authorization cancelled",
                "Authorization cancelled",
                if provider.is_empty() {
                    "OpenCode wasn't connected.".to_owned()
                } else {
                    format!("You didn't connect OpenCode to {}.", oauth_escape_html(provider))
                },
                "You can close this window.",
                "cancelled",
                None,
            ),
            _ => (
                "Authorization failed",
                "Authorization failed",
                if provider.is_empty() {
                    "OpenCode couldn't complete authorization.".to_owned()
                } else {
                    format!("OpenCode couldn't finish connecting to {}.", oauth_escape_html(provider))
                },
                "Close this window and try again from OpenCode.",
                "error",
                None,
            ),
        };
    let detail_html = match detail.map(str::trim).filter(|d| !d.is_empty()) {
        Some(text) => format!("<pre class=\"detail\" id=\"oc-detail\">{}</pre>", oauth_escape_html(text)),
        None => "<pre class=\"detail\" id=\"oc-detail\" hidden></pre>".to_owned(),
    };
    // Reuse the bootstrap document shell (head/styles) verbatim, swapping
    // title, card body, and script to this page's variant.
    let shell = oauth_bootstrap_page(provider, "/auth/token");
    let head_end = shell.find("<body>").unwrap_or(0) + "<body>".len();
    let tail_start = shell.rfind("\n  </body>").unwrap_or(shell.len());
    let head = shell[..head_end].replace("Finishing sign-in", &oauth_escape_html(title));
    let body = format!(
        "\n    <main class=\"card\" id=\"oc-card\" data-status=\"{status}\" role=\"status\" aria-live=\"polite\">\n      <div class=\"brand\">{WORDMARK}</div>\n      <div class=\"status\" aria-hidden=\"true\">\n        <span class=\"icon icon-pending\">{ICON_SPINNER}</span>\n        <span class=\"icon icon-success\">{ICON_CHECK}</span>\n        <span class=\"icon icon-error\">{ICON_CROSS}</span>\n        <span class=\"icon icon-cancelled\">{ICON_DASH}</span>\n      </div>\n      <h1 class=\"headline\" id=\"oc-headline\">{}</h1>\n      <p class=\"message\" id=\"oc-message\">{}</p>\n      {}\n      <p class=\"footnote\" id=\"oc-footnote\">{}</p>\n    </main>",
        oauth_escape_html(headline),
        message,
        detail_html,
        oauth_escape_html(footnote),
    );
    let script_html = match script {
        Some(code) => format!("\n    <script>{}</script>", code),
        None => String::new(),
    };
    format!("{head}{body}{script_html}{tail}", tail = &shell[tail_start..])
}

struct PoeFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>>,
    server: tokio::task::AbortHandle,
}

fn poe_callback_error(params: &std::collections::HashMap<String, String>, state: &str) -> Option<String> {
    if params.get("state").map(String::as_str) != Some(state) {
        return Some("Invalid OAuth state".into());
    }
    if let Some(iss) = params.get("iss")
        && iss != POE_ISSUER
    {
        return Some("Invalid OAuth issuer".into());
    }
    if params.contains_key("error") {
        let detail = params
            .get("error_description")
            .filter(|v| !v.is_empty())
            .or_else(|| params.get("error"))
            .cloned()
            .unwrap_or_else(|| "Authorization denied".into());
        return Some(if detail.contains(state) { "Poe authorization failed".into() } else { detail });
    }
    match params.get("code") {
        Some(code) if !code.trim().is_empty() => None,
        _ => Some("Missing authorization code".into()),
    }
}

fn poe_is_cancelled(params: &std::collections::HashMap<String, String>, state: &str) -> bool {
    params.get("state").map(String::as_str) == Some(state)
        && params.get("iss").is_none_or(|iss| iss == POE_ISSUER)
        && params.get("error").map(String::as_str) == Some("access_denied")
}

async fn poe_authorize() -> Result<PoeFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let verifier = oauth_random_state();
    let challenge = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref())
    };
    let state = oauth_random_state();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}{POE_CALLBACK_PATH}");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::Poe,
    });
    let listener_state = state.clone();
    let listener_sender = sender.clone();
    let listener_held = held.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let held = listener_held.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != POE_CALLBACK_PATH {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                if let Some(message) = poe_callback_error(&params, &expected_state) {
                    let page = if poe_is_cancelled(&params, &expected_state) {
                        oauth_callback_page("cancelled", "Poe", None)
                    } else {
                        oauth_callback_page("error", "Poe", Some(&message))
                    };
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(message));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                let accepted = {
                    let mut guard = sender.lock().await;
                    match guard.take() {
                        Some(sender) => {
                            let _ = sender.send(Ok(code));
                            true
                        }
                        None => false,
                    }
                };
                if !accepted {
                    let _ = socket
                        .write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 31\r\nconnection: close\r\n\r\nOAuth callback already received")
                        .await;
                    return;
                }
                // Hold the browser response open until the token exchange settles.
                *held.lock().await = Some(socket);
            });
        }
    });
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", POE_CLIENT_ID)
        .append_pair("redirect_uri", &redirect)
        .append_pair("scope", "apikey:create")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .finish();
    Ok(PoeFlow {
        url: format!("{POE_ISSUER}/oauth/authorize?{query}"),
        instructions: "Complete authorization in your browser. This window will close automatically.".into(),
        pending,
        receiver,
        held,
        server: server.abort_handle(),
    })
}

async fn poe_exchange(code: &str, pending: &PkcePending) -> Result<serde_json::Value, String> {
    let (status, value) = http_form_json(
        &poe_token_url(),
        &[
            ("grant_type", "authorization_code"),
            ("client_id", POE_CLIENT_ID),
            ("code", code),
            ("redirect_uri", pending.redirect.as_str()),
            ("code_verifier", pending.verifier.as_str()),
        ],
    )
    .await
    .map_err(|_| "Poe token exchange request failed".to_owned())?;
    if !(200..300).contains(&(status as usize)) {
        let detail = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .unwrap_or_default();
        let scrubbed =
            !detail.is_empty() && ![code, pending.verifier.as_str()].iter().any(|secret| detail.contains(secret));
        return Err(if scrubbed {
            format!("Poe token exchange failed: {detail}")
        } else {
            format!("Poe token exchange failed ({status})")
        });
    }
    let api_key = value.get("api_key").and_then(|v| v.as_str()).unwrap_or_default();
    if api_key.is_empty() || api_key.chars().any(char::is_whitespace) {
        return Err("Invalid Poe token response".into());
    }
    let expires = match value.get("api_key_expires_in") {
        None | Some(serde_json::Value::Null) => POE_MAX_EXPIRY_MS,
        Some(raw) => match raw.as_i64().filter(|seconds| *seconds >= 0) {
            Some(seconds) => match now_ms().checked_add(seconds.saturating_mul(1000)) {
                Some(expires) if expires <= POE_MAX_EXPIRY_MS => expires,
                _ => return Err("Invalid Poe API key expiry".into()),
            },
            None => return Err("Invalid Poe token response".into()),
        },
    };
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "browser",
        "access": api_key,
        "refresh": "",
        "expires": expires,
    }))
}

async fn poe_poll(
    mut flow: PoeFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    use tokio::io::AsyncWriteExt as _;
    let outcome: Result<serde_json::Value, String> = loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                match result {
                    Ok(Ok(code)) => {
                        let exchanged = poe_exchange(&code, &flow.pending).await;
                        if let Ok(mut held) = flow.held.try_lock()
                            && let Some(mut socket) = held.take()
                        {
                            let (status, page) = match &exchanged {
                                Ok(_) => (200, oauth_callback_page("success", "Poe", None)),
                                Err(message) => (400, oauth_callback_page("error", "Poe", Some(message))),
                            };
                            let reason = if status == 200 { "OK" } else { "Bad Request" };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                page.len(),
                                page
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        break exchanged;
                    }
                    Ok(Err(message)) => break Err(message),
                    Err(_) => break Err("cancelled".into()),
                }
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    break Err("cancelled".into());
                }
            }
        }
    };
    outcome
}

const SNOWFLAKE_CLIENT_ID: &str = "LOCAL_APPLICATION";

fn snowflake_normalize_account(value: Option<&serde_json::Value>) -> String {
    let Some(raw) = value.and_then(|v| v.as_str()) else { return String::new() };
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    match stripped.to_ascii_lowercase().strip_suffix(".snowflakecomputing.com") {
        Some(without) => stripped[..without.len()].to_owned(),
        None => stripped.to_owned(),
    }
}

fn snowflake_issuer(account: &str) -> String {
    // Probe seam mirroring the other builtin issuers; TS derives the
    // issuer from the account host.
    if let Ok(base) = std::env::var("OPENCODE_SNOWFLAKE_ISSUER_BASE") {
        let base = base.trim().trim_end_matches('/').to_owned();
        if !base.is_empty() {
            return base;
        }
    }
    format!("https://{account}.snowflakecomputing.com")
}

struct SnowflakeFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    server: tokio::task::AbortHandle,
}

async fn snowflake_authorize(answer: &serde_json::Map<String, serde_json::Value>) -> Result<SnowflakeFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let account = snowflake_normalize_account(answer.get("account"));
    if account.is_empty() {
        return Err("Snowflake account is required".into());
    }
    let role = answer.get("role").and_then(|v| v.as_str()).unwrap_or_default().trim().to_owned();
    let (verifier, challenge) = {
        use base64::Engine as _;
        use ring::rand::{SecureRandom as _, SystemRandom};
        let mut bytes = [0u8; 48];
        let _ = SystemRandom::new().fill(&mut bytes);
        let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let challenge =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref());
        (verifier, challenge)
    };
    let state = oauth_random_state();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::Snowflake { account: account.clone() },
    });
    let listener_state = state.clone();
    let listener_sender = sender.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let _method = parts.next().unwrap_or_default();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if path != "/" {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let code = params.get("code").cloned().unwrap_or_default();
                let error = if params.get("state").map(String::as_str) != Some(expected_state.as_str()) {
                    Some("Invalid OAuth state".to_owned())
                } else if let Some(detail) = params.get("error_description").filter(|v| !v.is_empty()) {
                    Some(detail.clone())
                } else if let Some(error) = params.get("error") {
                    Some(error.clone())
                } else if code.is_empty() {
                    Some("Missing authorization code".into())
                } else {
                    None
                };
                let page = match &error {
                    None => oauth_callback_page("success", "Snowflake", None),
                    Some(message)
                        if params.get("state").map(String::as_str) == Some(expected_state.as_str())
                            && params.get("error").map(String::as_str) == Some("access_denied") =>
                    {
                        let _ = message;
                        oauth_callback_page("cancelled", "Snowflake", None)
                    }
                    Some(message) => oauth_callback_page("error", "Snowflake", Some(message)),
                };
                let status = if error.is_none() { 200 } else { 400 };
                let reason = if status == 200 { "OK" } else { "Bad Request" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    page.len(),
                    page
                );
                let _ = socket.write_all(response.as_bytes()).await;
                if let Some(sender) = sender.lock().await.take() {
                    let _ = sender.send(match error {
                        None => Ok(code),
                        Some(message) => Err(message),
                    });
                }
            });
        }
    });
    let scope = if role.is_empty() {
        "refresh_token".to_owned()
    } else if role.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        format!("refresh_token session:role:{role}")
    } else {
        format!(
            "refresh_token session:role-encoded:{}",
            url::form_urlencoded::byte_serialize(role.as_bytes()).collect::<String>()
        )
    };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", SNOWFLAKE_CLIENT_ID)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("scope", &scope)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .finish();
    Ok(SnowflakeFlow {
        url: format!("{}/oauth/authorize?{}", snowflake_issuer(&account), query),
        instructions: "Complete Snowflake sign-in in your browser.".into(),
        pending,
        receiver,
        server: server.abort_handle(),
    })
}

async fn snowflake_token(account: &str, form: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    use base64::Engine as _;
    if account.is_empty() {
        return Err("Snowflake account is required".into());
    }
    let basic =
        base64::engine::general_purpose::STANDARD.encode(format!("{SNOWFLAKE_CLIENT_ID}:{SNOWFLAKE_CLIENT_ID}"));
    let mut params: Vec<(&str, &str)> = form.to_vec();
    params.push(("client_id", SNOWFLAKE_CLIENT_ID));
    let (status, raw, value) = http_form_raw_auth(
        &format!("{}/oauth/token-request", snowflake_issuer(account)),
        &params,
        &[("authorization", format!("Basic {basic}"))],
    )
    .await?;
    if !(200..300).contains(&(status as usize)) {
        // TS interpolates the raw response text, not a re-serialized body.
        return Err(format!("Snowflake token request failed ({status}): {raw}"));
    }
    let access = value.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    if access.is_empty() {
        return Err("Invalid Snowflake token response".into());
    }
    let refresh = value
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .or_else(|| form.iter().find(|(k, _)| *k == "refresh_token").map(|(_, v)| *v))
        .unwrap_or_default();
    if refresh.is_empty() {
        return Err("Snowflake token response did not include refresh_token".into());
    }
    let expires_in = value.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(600);
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "browser",
        "access": access,
        "refresh": refresh,
        "expires": now_ms() + expires_in * 1000,
        "metadata": { "account": account },
    }))
}

async fn http_form_json_auth(
    url: &str,
    params: &[(&str, &str)],
    extra_headers: &[(&str, String)],
) -> Result<(u16, serde_json::Value), String> {
    let (status, _, value) = http_form_raw_auth(url, params, extra_headers).await?;
    Ok((status, value))
}

/// Like `http_form_json_auth` but also returns the raw body text
/// (TS reads `response.text` verbatim for error messages).
async fn http_form_raw_auth(
    url: &str,
    params: &[(&str, &str)],
    extra_headers: &[(&str, String)],
) -> Result<(u16, String, serde_json::Value), String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("content-type".to_owned(), "application/x-www-form-urlencoded".to_owned());
    headers.insert("user-agent".to_owned(), oauth_user_agent());
    for (name, value) in extra_headers {
        headers.insert((*name).to_owned(), value.clone());
    }
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter().copied()).finish();
    let request = opencode_ai::transport::HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers,
        body: Some(Bytes::from(body)),
    };
    let response = transport.send(request).await.map_err(|error| error.to_string())?;
    let status = response.status;
    let mut bytes = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
    }
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    Ok((status, raw, value))
}

async fn snowflake_poll(
    mut flow: SnowflakeFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok(code)) => {
                        let pending = &flow.pending;
                        let account = match &pending.kind {
                            PkceKind::Snowflake { account } => account.as_str(),
                            _ => "",
                        };
                        snowflake_token(
                            account,
                            &[
                                ("grant_type", "authorization_code"),
                                ("code", code.as_str()),
                                ("redirect_uri", pending.redirect.as_str()),
                                ("code_verifier", pending.verifier.as_str()),
                            ],
                        )
                        .await
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

const LITELLM_TOO_OLD: &str = "This LiteLLM proxy doesn't offer browser sign-in, which needs LiteLLM v1.99.0 or later. Connect with a LiteLLM API key instead.";

fn litellm_resolve_root(input: Option<&str>) -> Option<String> {
    let raw = input?;
    let url = opencode_api_types::js::parse_url(raw.trim()).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let joined = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let trimmed = joined.trim_end_matches('/');
    Some(trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned())
}

fn litellm_configured_root(entries: &[opencode_api_types::ConfigEntry]) -> Option<String> {
    // TS `foldSettings(entries, "litellm", undefined)`: last defining
    // document wins for `settings.baseURL`.
    let mut base: Option<String> = None;
    for entry in entries {
        let opencode_api_types::ConfigEntry::Document(document) = entry else { continue };
        if let Some(providers) = &document.info.providers
            && let Some(provider) = providers.get("litellm")
            && let Some(settings) = &provider.settings
            && let Some(value) = settings.extra.get("baseURL").and_then(|v| v.as_ref()).and_then(|v| v.as_str())
        {
            base = Some(value.to_owned());
        }
    }
    base.as_deref().and_then(|value| litellm_resolve_root(Some(value)))
}

async fn litellm_discover(root: &str) -> Result<LitellmSign, String> {
    let url = format!("{root}/.well-known/litellm-cli-auth");
    let fetched =
        tokio::time::timeout(std::time::Duration::from_secs(15), http_json_status("GET", &url, None, &[])).await;
    let (status, value) = match fetched {
        Ok(Ok(pair)) => pair,
        _ => return Err(format!("Couldn't reach the LiteLLM proxy at {root}. Check its URL and try again.")),
    };
    if status >= 400 {
        return Err(LITELLM_TOO_OLD.into());
    }
    let contract_version = value.get("contract_version").and_then(|v| v.as_i64());
    let issuer = value.get("issuer").and_then(|v| v.as_str()).unwrap_or_default();
    let authorization_endpoint = value.get("authorization_endpoint").and_then(|v| v.as_str()).unwrap_or_default();
    let token_endpoint = value.get("token_endpoint").and_then(|v| v.as_str()).unwrap_or_default();
    let registration_endpoint = value.get("registration_endpoint").and_then(|v| v.as_str()).unwrap_or_default();
    let revocation_endpoint = value.get("revocation_endpoint").and_then(|v| v.as_str()).unwrap_or_default();
    let resource = value.get("resource").and_then(|v| v.as_str()).unwrap_or_default();
    let methods = value.get("code_challenge_methods_supported").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if contract_version != Some(1)
        || issuer.is_empty()
        || authorization_endpoint.is_empty()
        || token_endpoint.is_empty()
        || registration_endpoint.is_empty()
        || revocation_endpoint.is_empty()
        || resource.is_empty()
    {
        return Err(LITELLM_TOO_OLD.into());
    }
    if !methods.iter().any(|method| method.as_str() == Some("S256")) {
        return Err("This LiteLLM proxy doesn't support PKCE S256 sign-in".into());
    }
    if litellm_resolve_root(Some(issuer)).as_deref() != Some(root) {
        return Err(format!("This LiteLLM proxy signs in at {issuer}. Set that as its URL, then sign in again."));
    }
    let origin =
        opencode_api_types::js::parse_url(root).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
    let foreign: Vec<&str> =
        [authorization_endpoint, token_endpoint, registration_endpoint, revocation_endpoint, resource]
            .into_iter()
            .filter(|endpoint| {
                opencode_api_types::js::parse_url(endpoint)
                    .map_or(true, |url| url.origin().ascii_serialization() != origin)
            })
            .collect();
    if !foreign.is_empty() {
        return Err(format!("LiteLLM's sign-in names endpoints outside {origin}: {}", foreign.join(", ")));
    }
    Ok(LitellmSign {
        base_url: root.to_owned(),
        client_id: String::new(),
        token_endpoint: token_endpoint.to_owned(),
        revocation_endpoint: revocation_endpoint.to_owned(),
        resource: resource.to_owned(),
        authorization_endpoint: authorization_endpoint.to_owned(),
        registration_endpoint: registration_endpoint.to_owned(),
        team_name: None,
    })
}

async fn litellm_post_json(url: &str, body: &serde_json::Value) -> Result<serde_json::Value, String> {
    let fetched =
        tokio::time::timeout(std::time::Duration::from_secs(15), http_json_status("POST", url, Some(body), &[])).await;
    let (status, value) = fetched.map_err(|_| "timeout".to_owned())??;
    if !(200..300).contains(&(status as usize)) {
        let detail = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("detail").and_then(|v| v.as_str()))
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("LiteLLM refused the sign-in: {detail}"));
    }
    Ok(value)
}

/// TS `post` refusal shape: the OAuth `code` (when the proxy sent
/// one) plus the human reason TS derives from the error body.
async fn litellm_post_form_typed(
    url: &str,
    params: &[(&str, &str)],
) -> Result<serde_json::Value, (Option<String>, String)> {
    let fetched = tokio::time::timeout(std::time::Duration::from_secs(15), http_form_json_auth(url, params, &[])).await;
    let (status, value) = match fetched {
        Ok(Ok(pair)) => pair,
        Ok(Err(message)) => return Err((None, message)),
        Err(_) => return Err((None, "timeout".to_owned())),
    };
    if !(200..300).contains(&(status as usize)) {
        let code = value.get("error").and_then(|v| v.as_str()).map(ToOwned::to_owned);
        let reason = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("detail").and_then(|v| v.as_str()))
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err((code, reason));
    }
    Ok(value)
}

async fn litellm_post_form(url: &str, params: &[(&str, &str)]) -> Result<serde_json::Value, String> {
    litellm_post_form_typed(url, params).await.map_err(|(_, reason)| format!("LiteLLM refused the sign-in: {reason}"))
}

/// TS `decodeSignIn(value.metadata)`: the persisted `SignIn` fields
/// that renewal/revocation need. Optionals must be strings when
/// present, exactly like the TS schema.
fn litellm_sign_from_metadata(metadata: Option<&serde_json::Value>) -> Option<LitellmSign> {
    let metadata = metadata?.as_object()?;
    let field = |key: &str| metadata.get(key).and_then(|v| v.as_str()).map(ToOwned::to_owned);
    let optional = |key: &str| -> Option<Option<String>> {
        match metadata.get(key) {
            None => Some(None),
            Some(value) => value.as_str().map(|text| Some(text.to_owned())),
        }
    };
    let _ = optional("userID")?;
    let _ = optional("teamID")?;
    let team_name = optional("teamName")?;
    Some(LitellmSign {
        base_url: field("baseURL")?,
        client_id: field("clientID")?,
        token_endpoint: field("tokenEndpoint")?,
        revocation_endpoint: field("revocationEndpoint")?,
        resource: field("resource")?,
        authorization_endpoint: String::new(),
        registration_endpoint: String::new(),
        team_name,
    })
}

struct LitellmFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>>,
    server: tokio::task::AbortHandle,
}

async fn litellm_authorize(
    answer: &serde_json::Map<String, serde_json::Value>,
    configured_root: Option<String>,
) -> Result<LitellmFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let env_root = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|value| litellm_resolve_root(Some(&value)));
    let root = configured_root
        .or_else(|| litellm_resolve_root(answer.get("baseURL").and_then(|v| v.as_str())))
        .or(env_root)
        .ok_or_else(|| "Enter your LiteLLM proxy URL".to_owned())?;
    let contract = litellm_discover(&root).await?;
    let state = oauth_random_state();
    let verifier = oauth_random_state();
    let challenge = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref())
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let listener_sender = sender.clone();
    let listener_held = held.clone();
    let listener_state = state.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let held = listener_held.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != "/callback" {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                if params.get("state").map(String::as_str) != Some(expected_state.as_str()) {
                    let page = oauth_callback_page("error", "", Some("Invalid OAuth state"));
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    return;
                }
                if let Some(error) = params.get("error_description").or_else(|| params.get("error")) {
                    let page = oauth_callback_page("error", "LiteLLM", Some(error));
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(error.clone()));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                if code.is_empty() {
                    let _ = socket
                        .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 25\r\nconnection: close\r\n\r\nMissing authorization code")
                        .await;
                    return;
                }
                let accepted = {
                    let mut guard = sender.lock().await;
                    match guard.take() {
                        Some(sender) => {
                            let _ = sender.send(Ok(code));
                            true
                        }
                        None => false,
                    }
                };
                if !accepted {
                    let _ = socket
                        .write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 31\r\nconnection: close\r\n\r\nOAuth callback already received")
                        .await;
                    return;
                }
                *held.lock().await = Some(socket);
            });
        }
    });
    let abort_handle = server.abort_handle();
    let registered = litellm_post_json(
        &contract.registration_endpoint.clone(),
        &serde_json::json!({
            "client_name": "opencode",
            "redirect_uris": [redirect],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        }),
    )
    .await;
    let client_id = match registered {
        Ok(value) => value.get("client_id").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        Err(message) => {
            abort_handle.abort();
            return Err(message);
        }
    };
    if client_id.is_empty() {
        abort_handle.abort();
        return Err("Invalid LiteLLM registration response".into());
    }
    let sign = LitellmSign { client_id: client_id.clone(), ..contract };
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::Litellm { sign: sign.clone() },
    });
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("resource", &sign.resource)
        .finish();
    let authorization_endpoint = sign.authorization_endpoint.clone();
    Ok(LitellmFlow {
        url: format!("{authorization_endpoint}?{query}"),
        instructions: "Sign in to LiteLLM in your browser and approve OpenCode. This window will close automatically."
            .into(),
        pending,
        receiver,
        held,
        server: abort_handle,
    })
}

/// TS `tokens(...)`: builds the credential from a token response
/// (decode-validated like TS's schema: non-empty access/refresh,
/// `expires_in > 0`). Shared by the code exchange and renewal.
/// The `/team/info` enrichment runs only on the initial exchange
/// (TS `withTeamName` wraps the connect callback); renewals keep
/// the stored `teamName` from the sign-in.
async fn litellm_tokens_value(
    sign: &LitellmSign,
    tokens: &serde_json::Value,
    lookup_team: bool,
) -> Result<serde_json::Value, String> {
    let access = tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    let refresh = tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default();
    let expires_in = tokens.get("expires_in").and_then(|v| v.as_i64());
    if access.is_empty() || refresh.is_empty() || !expires_in.is_some_and(|seconds| seconds > 0) {
        return Err("Invalid LiteLLM token response".into());
    }
    let mut metadata = serde_json::Map::new();
    metadata.insert("baseURL".to_owned(), serde_json::json!(sign.base_url));
    metadata.insert("clientID".to_owned(), serde_json::json!(sign.client_id));
    metadata.insert("tokenEndpoint".to_owned(), serde_json::json!(sign.token_endpoint));
    metadata.insert("revocationEndpoint".to_owned(), serde_json::json!(sign.revocation_endpoint));
    metadata.insert("resource".to_owned(), serde_json::json!(sign.resource));
    if let Some(user_id) = tokens.get("user_id").and_then(|v| v.as_str()).filter(|v| !v.is_empty()) {
        metadata.insert("userID".to_owned(), serde_json::json!(user_id));
    }
    let team_id = tokens.get("team_id").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(ToOwned::to_owned);
    if let Some(team_id) = &team_id {
        metadata.insert("teamID".to_owned(), serde_json::json!(team_id));
    }
    if let Some(team_name) = &sign.team_name {
        metadata.insert("teamName".to_owned(), serde_json::json!(team_name));
    }
    let mut credential = serde_json::json!({
        "type": "oauth",
        "methodID": "browser",
        "access": access,
        "refresh": refresh,
        "expires": now_ms() + expires_in.unwrap_or(0) * 1000,
        "metadata": serde_json::Value::Object(metadata),
    });
    if lookup_team && let Some(team_id) = team_id {
        let team_url = format!(
            "{}/team/info?team_id={}",
            sign.base_url,
            url::form_urlencoded::byte_serialize(team_id.as_bytes()).collect::<String>()
        );
        let team_name = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            http_json_status("GET", &team_url, None, &[("authorization", format!("Bearer {access}"))]),
        )
        .await
        .ok()
        .and_then(|result| result.ok())
        .filter(|(status, _)| *status < 400)
        .and_then(|(_, value)| {
            value
                .get("team_info")
                .and_then(|info| info.get("team_alias"))
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
        });
        if let Some(team_name) = team_name.filter(|name| !name.is_empty()) {
            credential["metadata"]["teamName"] = serde_json::json!(team_name);
        }
    }
    Ok(credential)
}

async fn litellm_exchange(code: &str, pending: &PkcePending) -> Result<serde_json::Value, String> {
    let PkceKind::Litellm { sign } = &pending.kind else {
        return Err("Invalid LiteLLM sign-in state".into());
    };
    let tokens = litellm_post_form(
        &sign.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", pending.redirect.as_str()),
            ("client_id", sign.client_id.as_str()),
            ("code_verifier", pending.verifier.as_str()),
            ("resource", sign.resource.as_str()),
        ],
    )
    .await?;
    litellm_tokens_value(sign, &tokens, true).await
}

/// TS `renew`: refresh_token grant against the sign-in's own token
/// endpoint. `invalid_grant` becomes the final `RenewalRefused`
/// message; any other refusal keeps the plain `Refusal` message.
pub(super) async fn litellm_renew_value(stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(sign) = litellm_sign_from_metadata(stored.get("metadata")) else {
        return Err("LiteLLM refused to renew your sign-in (the sign-in is missing its LiteLLM details). Sign in with LiteLLM again.".into());
    };
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let tokens = litellm_post_form_typed(
        &sign.token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", sign.client_id.as_str()),
            ("resource", sign.resource.as_str()),
        ],
    )
    .await
    .map_err(|(code, reason)| {
        if code.as_deref() == Some("invalid_grant") {
            format!("LiteLLM refused to renew your sign-in ({reason}). Sign in with LiteLLM again.")
        } else {
            format!("LiteLLM refused the sign-in: {reason}")
        }
    })?;
    litellm_tokens_value(&sign, &tokens, false).await
}

/// TS `revoke`: posts the refresh token to the sign-in's own
/// revocation endpoint; a credential without sign-in details
/// revokes nothing. The caller applies TS's 5s timeout.
pub(super) async fn litellm_revoke_value(stored: &serde_json::Value) -> Result<(), String> {
    let Some(sign) = litellm_sign_from_metadata(stored.get("metadata")) else {
        return Ok(());
    };
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    litellm_post_form(
        &sign.revocation_endpoint,
        &[("token", refresh), ("token_type_hint", "refresh_token"), ("client_id", sign.client_id.as_str())],
    )
    .await?;
    Ok(())
}

async fn litellm_poll(
    mut flow: LitellmFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    use tokio::io::AsyncWriteExt as _;
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok(code)) => {
                        let exchanged = litellm_exchange(&code, &flow.pending).await;
                        if let Ok(mut held) = flow.held.try_lock()
                            && let Some(mut socket) = held.take()
                        {
                            let (status, page) = match &exchanged {
                                Ok(_) => (200, oauth_callback_page("success", "LiteLLM", None)),
                                Err(message) => (400, oauth_callback_page("error", "LiteLLM", Some(message))),
                            };
                            let reason = if status == 200 { "OK" } else { "Bad Request" };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                page.len(),
                                page
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        exchanged
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

const GITLAB_BUNDLED_CLIENT_ID: &str = "fd180700a8f9c5d5557aca231632dd0611a1135a3bb510a741d5a988a3394fa7";
const GITLAB_LEGACY_CLIENT_ID: &str = "1d89f9fdb23ee96d4e603201f6861dab6e143c5c3c00469a018a2d94bdc03d4e";
const GITLAB_CALLBACK_PORT: u16 = 8080;

fn gitlab_callback_port() -> u16 {
    std::env::var("OPENCODE_GITLAB_CALLBACK_PORT")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .unwrap_or(GITLAB_CALLBACK_PORT)
}

fn gitlab_describe_client(client_id: &str) -> String {
    let source = if client_id == GITLAB_BUNDLED_CLIENT_ID {
        "bundled default"
    } else if client_id == GITLAB_LEGACY_CLIENT_ID {
        "opencode-gitlab-auth application"
    } else {
        "from GITLAB_OAUTH_CLIENT_ID"
    };
    format!("client_id used: {}... ({source})", &client_id[..client_id.len().min(12)])
}

/// TS `credentialInstanceUrl`: the recorded instance, else the
/// ambient default (`GITLAB_INSTANCE_URL` env or gitlab.com).
fn gitlab_credential_instance_url(metadata: Option<&serde_json::Value>) -> String {
    metadata
        .and_then(|m| m.get("instanceUrl"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("GITLAB_INSTANCE_URL").ok())
        .unwrap_or_else(|| "https://gitlab.com".to_owned())
}

/// TS `credentialClientID`: the recorded client, else the env
/// override (trimmed, non-empty), else the legacy application.
fn gitlab_credential_client_id(metadata: Option<&serde_json::Value>) -> String {
    metadata
        .and_then(|m| m.get("clientID"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("GITLAB_OAUTH_CLIENT_ID")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| GITLAB_LEGACY_CLIENT_ID.to_owned())
}

fn gitlab_describe_refresh_failure(detail: &str, client_id: &str) -> String {
    format!(
        "{detail}\n\nThe GitLab refresh token was revoked, expired, or issued to a different OAuth application ({}). Sign in to GitLab again.",
        gitlab_describe_client(client_id)
    )
}

/// TS `describeGrantFailure` for the connect exchange; the
/// refresh path uses `describeRefreshFailure` instead.
fn gitlab_describe_grant_failure(detail: &str, client_id: &str, redirect_uri: &str) -> String {
    let custom = client_id != GITLAB_BUNDLED_CLIENT_ID;
    let mut hints = vec![
        "the authorization code was already used, or came from an older login attempt. Codes are single-use and bound to one PKCE verifier, so a stale browser tab or a reloaded callback page fails here. Start a completely fresh login.".to_owned(),
        format!("redirect_uri sent: {redirect_uri} — the application must register this exactly"),
        gitlab_describe_client(client_id),
    ];
    if custom {
        hints.push(
            "confirm that application registers the redirect URI above, grants the `api` scope, and is NOT marked \"Confidential\" (PKCE requires a public client). Unset GITLAB_OAUTH_CLIENT_ID to fall back to the bundled application.".to_owned(),
        );
    }
    format!("{detail}\n\nLikely causes:\n- {}", hints.join("\n- "))
}

struct GitlabFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>>,
    server: tokio::task::AbortHandle,
}

async fn gitlab_authorize(answer: &serde_json::Map<String, serde_json::Value>) -> Result<GitlabFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let override_id =
        std::env::var("GITLAB_OAUTH_CLIENT_ID").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let client_id = override_id.clone().unwrap_or_else(|| GITLAB_BUNDLED_CLIENT_ID.to_owned());
    let answer_instance =
        answer.get("instanceUrl").and_then(|v| v.as_str()).map(|v| v.trim()).filter(|v| !v.is_empty());
    let raw_instance = answer_instance
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("GITLAB_INSTANCE_URL").ok())
        .unwrap_or_else(|| "https://gitlab.com".to_owned());
    let url = opencode_api_types::js::parse_url(&raw_instance)
        .map_err(|error| format!("Invalid GitLab instance URL: {error}"))?;
    let instance_url = format!("{}{}", url.origin().ascii_serialization(), url.path().trim_end_matches('/'));
    if override_id.is_none() && url.host_str() != Some("gitlab.com") {
        let redirect_uri = format!("http://127.0.0.1:{}/callback", gitlab_callback_port());
        return Err(format!(
            "The bundled GitLab OAuth application only exists on gitlab.com. To sign in to {}, register an OAuth application there with redirect URI {redirect_uri} and the `api` scope (not marked \"Confidential\"), then set GITLAB_OAUTH_CLIENT_ID to its application ID.",
            url.host_str().unwrap_or_default()
        ));
    }
    let verifier = oauth_random_state();
    let challenge = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref())
    };
    let state = oauth_random_state();
    let port = gitlab_callback_port();
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            return Err(format!(
                "GitLab login needs local port {port}, but it is already in use. Stop the process using that port and try again."
            ));
        }
        Err(error) => return Err(error.to_string()),
    };
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::Gitlab { instance_url: instance_url.clone(), client_id: client_id.clone() },
    });
    let listener_sender = sender.clone();
    let listener_held = held.clone();
    let listener_state = state.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let held = listener_held.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != "/callback" {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let state_ok = params.get("state").map(String::as_str) == Some(expected_state.as_str());
                let error: Option<String> = if !state_ok {
                    Some("Invalid OAuth state".into())
                } else if params.contains_key("error") {
                    Some(
                        params
                            .get("error_description")
                            .filter(|v| !v.is_empty())
                            .or_else(|| params.get("error"))
                            .cloned()
                            .unwrap_or_else(|| "Authorization denied".into()),
                    )
                } else {
                    match params.get("code") {
                        Some(code) if !code.trim().is_empty() => None,
                        _ => Some("Missing authorization code".into()),
                    }
                };
                if let Some(message) = error {
                    let cancelled_page = state_ok && params.get("error").map(String::as_str) == Some("access_denied");
                    let page = if cancelled_page {
                        oauth_callback_page("cancelled", "GitLab", None)
                    } else {
                        oauth_callback_page("error", "GitLab", Some(&message))
                    };
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(message));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                let accepted = {
                    let mut guard = sender.lock().await;
                    match guard.take() {
                        Some(sender) => {
                            let _ = sender.send(Ok(code));
                            true
                        }
                        None => false,
                    }
                };
                if !accepted {
                    let _ = socket
                        .write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 31\r\nconnection: close\r\n\r\nOAuth callback already received")
                        .await;
                    return;
                }
                *held.lock().await = Some(socket);
            });
        }
    });
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("response_type", "code")
        .append_pair("state", &state)
        .append_pair("scope", "api")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .finish();
    Ok(GitlabFlow {
        url: format!("{instance_url}/oauth/authorize?{query}"),
        instructions: "Complete authorization in your browser. This window will close automatically.".into(),
        pending,
        receiver,
        held,
        server: server.abort_handle(),
    })
}

/// TS `singleFlight`: concurrent refreshes of one refresh token
/// join a single exchange; a success is retained 60s so a caller
/// still holding the rotated token reuses it, a failure is
/// dropped so the next caller retries. Keyed by
/// `{instanceUrl}\0{refresh}` like TS.
type GitlabRefreshOutcome = Option<Result<serde_json::Value, String>>;

fn gitlab_refreshing() -> &'static std::sync::Mutex<
    std::collections::HashMap<
        String,
        (i64, tokio::sync::watch::Sender<GitlabRefreshOutcome>, tokio::sync::watch::Receiver<GitlabRefreshOutcome>),
    >,
> {
    static REFRESHING: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<
                String,
                (
                    i64,
                    tokio::sync::watch::Sender<GitlabRefreshOutcome>,
                    tokio::sync::watch::Receiver<GitlabRefreshOutcome>,
                ),
            >,
        >,
    > = std::sync::OnceLock::new();
    REFRESHING.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

const GITLAB_REFRESH_RETENTION_MS: i64 = 60_000;

async fn gitlab_exchange(code: &str, pending: &PkcePending) -> Result<serde_json::Value, String> {
    let PkceKind::Gitlab { instance_url, client_id } = &pending.kind else {
        return Err("Invalid GitLab sign-in state".into());
    };
    let (status, value) = http_form_json(
        &format!("{instance_url}/oauth/token"),
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", pending.redirect.as_str()),
            ("code_verifier", pending.verifier.as_str()),
            ("client_id", client_id.as_str()),
        ],
    )
    .await
    .map_err(|_| "GitLab token exchange request failed".to_owned())?;
    if !(200..300).contains(&(status as usize)) {
        let detail = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        let rejected =
            matches!(value.get("error").and_then(|v| v.as_str()), Some("invalid_grant") | Some("invalid_client"));
        return Err(if rejected {
            gitlab_describe_grant_failure(&detail, client_id, &pending.redirect)
        } else {
            detail
        });
    }
    let access = value.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    let refresh = value.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default();
    if access.is_empty() || refresh.is_empty() {
        return Err("Invalid GitLab token response".into());
    }
    let expires_in = value.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(7200);
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "pkce",
        "access": access,
        "refresh": refresh,
        "expires": now_ms() + expires_in * 1000,
        "metadata": { "instanceUrl": instance_url, "clientID": client_id },
    }))
}

async fn gitlab_poll(
    mut flow: GitlabFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    use tokio::io::AsyncWriteExt as _;
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok(code)) => {
                        let exchanged = gitlab_exchange(&code, &flow.pending).await;
                        if let Ok(mut held) = flow.held.try_lock()
                            && let Some(mut socket) = held.take()
                        {
                            let (status, page) = match &exchanged {
                                Ok(_) => (200, oauth_callback_page("success", "GitLab", None)),
                                Err(message) => (400, oauth_callback_page("error", "GitLab", Some(message))),
                            };
                            let reason = if status == 200 { "OK" } else { "Bad Request" };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                page.len(),
                                page
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        exchanged
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

/// TS xAI `refresh`: form POST refresh_token grant; the refreshed
/// credential keeps the stored refresh token when the response omits
/// one and preserves stored metadata (TS `credential(methodID, tokens,
/// value.refresh, value.metadata)`).
pub(super) async fn xai_refresh_value(stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    let issuer = xai_issuer();
    let current_refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let (status, value) = http_form_json(
        &format!("{issuer}/token"),
        &[("grant_type", "refresh_token"), ("refresh_token", current_refresh), ("client_id", XAI_CLIENT_ID)],
    )
    .await?;
    if status >= 400 {
        let detail = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .unwrap_or_default();
        return Err(if detail.is_empty() {
            format!("xAI request failed ({status})")
        } else {
            format!("xAI request failed ({status}): {detail}")
        });
    }
    let refresh =
        value.get("refresh_token").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).unwrap_or(current_refresh);
    if refresh.is_empty() {
        return Err("xAI token response is missing refresh_token".into());
    }
    let mut credential = serde_json::json!({
        "type": "oauth",
        "methodID": "device",
        "refresh": refresh,
        "access": value.get("access_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "expires": xai_token_expiration(&value),
    });
    if let Some(metadata) = stored.get("metadata").filter(|v| !v.is_null()) {
        credential["metadata"] = metadata.clone();
    }
    Ok(credential)
}

/// TS xAI `revoke`: form POST of the refresh token; non-OK fails with
/// `xAI revocation failed ({status})` (callers swallow/log it).
pub(super) async fn xai_revoke_value(stored: &serde_json::Value) -> Result<(), String> {
    let issuer = xai_issuer();
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let (status, _) = http_form_json(
        &format!("{issuer}/revoke"),
        &[("token", refresh), ("token_type_hint", "refresh_token"), ("client_id", XAI_CLIENT_ID)],
    )
    .await?;
    if status >= 400 {
        return Err(format!("xAI revocation failed ({status})"));
    }
    Ok(())
}

/// TS Snowflake `refresh`: an environment token
/// (`SNOWFLAKE_CORTEX_TOKEN` ?? `SNOWFLAKE_CORTEX_PAT`, non-empty)
/// short-circuits to the stored value; otherwise the refresh_token
/// grant runs through the same exchange as authorize.
/// TS Snowflake `retry` hook body (second attempt on a 401): refreshes
/// the active snowflake-cortex browser credential in place
/// (`credentials.update` after `refresh`); env tokens short-circuit.
/// Returns the refreshed credential's access token when the forced
/// refresh landed (the caller re-resolves the provider settings from
/// the credential, like TS `credentialSettings` on each preparation).
pub(super) async fn snowflake_retry_hook(store: &Store) -> Option<String> {
    let env_token = std::env::var("SNOWFLAKE_CORTEX_TOKEN")
        .or_else(|_| std::env::var("SNOWFLAKE_CORTEX_PAT"))
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    if env_token {
        return None;
    }
    let entries = match store.credential_all().await {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    let Some(entry) = entries.into_iter().find(|entry| {
        entry.integration_id.as_str() == "snowflake-cortex"
            && entry.active
            && matches!(&entry.value, opencode_api_types::CredentialValue::Oauth(_))
            && entry.value.method_id() == Some("browser")
    }) else {
        return None;
    };
    let stored = serde_json::to_value(&entry.value).unwrap_or(serde_json::Value::Null);
    match snowflake_refresh_value(&stored).await {
        Ok(refreshed) => {
            let access = refreshed.get("access").and_then(|v| v.as_str()).map(ToOwned::to_owned);
            match store.credential_update_value(&entry.id.to_string(), &refreshed).await {
                Ok(_) => access,
                Err(_) => None,
            }
        }
        Err(_) => None,
    }
}

/// Which ChatGPT sign-in variant the active `openai` OAuth credential
/// is, for the TS builtin `model.request` hooks (`openai.ts` legacy vs
/// `chatgpt.ts` token-sharing), plus its `accountID` metadata for the
/// legacy Codex `chatgpt-account-id` header. `None` when inactive.
pub(super) async fn openai_chatgpt_variant(store: &Store) -> Option<(&'static str, Option<String>)> {
    let entries = store.credential_all().await.ok()?;
    entries.iter().find_map(|entry| {
        if entry.integration_id.as_str() != "openai" || !entry.active {
            return None;
        }
        let opencode_api_types::CredentialValue::Oauth(oauth) = &entry.value else { return None };
        let variant = match oauth.method_id.as_str() {
            "chatgpt-token-sharing" => "sharing",
            "chatgpt-browser" | "chatgpt-headless" => "legacy",
            _ => return None,
        };
        let account_id = oauth
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("accountID"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        Some((variant, account_id))
    })
}

/// TS Google AI Plan second `retry` hook (401 on attempt 2): refreshes
/// the active `google-ai-plan` OAuth credential only when its stored
/// access token still equals the rejected one (compare-and-set like
/// TS `credentials.refresh({stale})`), returning the new access token
/// for the caller's settings rebuild. Other providers/methods: no-op.
pub(super) async fn google_retry_hook(store: &Store, rejected_access: &str) -> Option<String> {
    let entries = match store.credential_all().await {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    let Some(entry) = entries.into_iter().find(|entry| {
        entry.integration_id.as_str() == "google-ai-plan"
            && entry.active
            && entry.value.method_id() == Some("google")
            && matches!(&entry.value, opencode_api_types::CredentialValue::Oauth(oauth) if oauth.access == rejected_access)
    }) else {
        return None;
    };
    let stored = serde_json::to_value(&entry.value).unwrap_or(serde_json::Value::Null);
    match google_refresh_value(&stored).await {
        Ok(refreshed) => {
            let access = refreshed.get("access").and_then(|v| v.as_str()).map(ToOwned::to_owned);
            match store.credential_update_value(&entry.id.to_string(), &refreshed).await {
                Ok(_) => access,
                Err(_) => None,
            }
        }
        Err(_) => None,
    }
}

pub(super) async fn snowflake_refresh_value(stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    let env_token = std::env::var("SNOWFLAKE_CORTEX_TOKEN")
        .or_else(|_| std::env::var("SNOWFLAKE_CORTEX_PAT"))
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    if env_token {
        return Ok(stored.clone());
    }
    let account = snowflake_normalize_account(stored.get("metadata").and_then(|m| m.get("account")));
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    snowflake_token(&account, &[("grant_type", "refresh_token"), ("refresh_token", refresh)]).await
}

async fn gitlab_refresh_exchange(
    instance_url: &str,
    client_id: &str,
    refresh_token: &str,
) -> Result<serde_json::Value, String> {
    let redirect_uri = format!("http://127.0.0.1:{}/callback", gitlab_callback_port());
    let (status, value) = http_form_json(
        &format!("{instance_url}/oauth/token"),
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", client_id),
        ],
    )
    .await
    .map_err(|_| "GitLab token exchange request failed".to_owned())?;
    if !(200..300).contains(&(status as usize)) {
        let detail = value
            .get("error_description")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"));
        let rejected =
            matches!(value.get("error").and_then(|v| v.as_str()), Some("invalid_grant") | Some("invalid_client"));
        return Err(if rejected { gitlab_describe_refresh_failure(&detail, client_id) } else { detail });
    }
    let access = value.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    let refresh = value.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default();
    if access.is_empty() || refresh.is_empty() {
        return Err("Invalid GitLab token response".into());
    }
    let expires_in = value.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(7200);
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "pkce",
        "access": access,
        "refresh": refresh,
        "expires": now_ms() + expires_in * 1000,
        "metadata": { "instanceUrl": instance_url, "clientID": client_id },
    }))
}

/// TS GitLab `refresh`: single-flighted exchange (see
/// `gitlab_refreshing`) against the credential's instance/client.
pub(super) async fn gitlab_refresh_value(stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    let instance_url = gitlab_credential_instance_url(stored.get("metadata"));
    let client_id = gitlab_credential_client_id(stored.get("metadata"));
    let refresh_token = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let key = format!("{instance_url}\0{refresh_token}");
    let (tx, mut rx, is_leader) = {
        let now = now_ms();
        let mut guard = gitlab_refreshing().lock().expect("gitlab refreshing poisoned");
        guard.retain(|_, (until, _, _)| *until >= now);
        match guard.get(&key) {
            Some((_, tx, rx)) => (tx.clone(), rx.clone(), false),
            None => {
                let (tx, rx) = tokio::sync::watch::channel(None);
                guard.insert(key.clone(), (i64::MAX, tx.clone(), rx.clone()));
                (tx, rx, true)
            }
        }
    };
    if !is_leader {
        loop {
            if let Some(outcome) = rx.borrow().clone() {
                return outcome;
            }
            if rx.changed().await.is_err() {
                return Err("GitLab token exchange request failed".into());
            }
        }
    }
    let outcome = gitlab_refresh_exchange(&instance_url, &client_id, &refresh_token).await;
    let _ = tx.send(Some(outcome.clone()));
    {
        let mut guard = gitlab_refreshing().lock().expect("gitlab refreshing poisoned");
        if outcome.is_ok() {
            if let Some((until, _, _)) = guard.get_mut(&key) {
                *until = now_ms() + GITLAB_REFRESH_RETENTION_MS;
            }
        } else {
            guard.remove(&key);
        }
    }
    outcome
}

/// TS GitLab `revoke`: posts the refresh token to the credential
/// instance's revoke endpoint; non-2xx fails with
/// `GitLab revocation failed: HTTP {status}` (callers swallow/log
/// it). The caller applies TS's 5s timeout.
pub(super) async fn gitlab_revoke_value(stored: &serde_json::Value) -> Result<(), String> {
    let instance_url = gitlab_credential_instance_url(stored.get("metadata"));
    let client_id = gitlab_credential_client_id(stored.get("metadata"));
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let (status, _) = http_form_json(
        &format!("{instance_url}/oauth/revoke"),
        &[("token", refresh), ("token_type_hint", "refresh_token"), ("client_id", client_id.as_str())],
    )
    .await
    .map_err(|error| error.to_string())?;
    if !(200..300).contains(&(status as usize)) {
        return Err(format!("GitLab revocation failed: HTTP {status}"));
    }
    Ok(())
}

/// Whether a builtin oauth method registers a `refresh` in TS
/// (xAI device exchanges the refresh token; Poe browser does an
/// expiry-only check; Snowflake browser exchanges unless an env
/// token is set; LiteLLM browser renews against the sign-in's own
/// token endpoint; GitLab pkce exchanges single-flighted; Google
/// AI Plan renews DPoP-bound; Copilot device registers neither
/// and its credential never expires).
pub(super) fn builtin_has_refresh(integration_id: &str, method_id: &str) -> bool {
    (integration_id == "xai" && method_id == "device")
        || (integration_id == "poe" && method_id == "browser")
        || (integration_id == "snowflake-cortex" && method_id == "browser")
        || (integration_id == "litellm" && method_id == "browser")
        || (integration_id == "gitlab" && method_id == "pkce")
        || (integration_id == "google-ai-plan" && method_id == "google")
        || (integration_id == "openai" && method_id == "chatgpt-token-sharing")
        || (integration_id == "openai" && method_id == "chatgpt-browser")
        || (integration_id == "openai" && method_id == "chatgpt-headless")
}

/// Runs a builtin oauth `refresh` (TS registration) and returns the
/// refreshed credential value. Poe's refresh never exchanges: the
/// stored key is returned while unexpired and fails once
/// `expires <= now` with TS's exact message.
pub(super) async fn builtin_refresh_value(
    integration_id: &str,
    method_id: &str,
    stored: &serde_json::Value,
    root: &str,
) -> Result<serde_json::Value, String> {
    if integration_id == "xai" && method_id == "device" {
        return xai_refresh_value(stored).await;
    }
    if integration_id == "poe" && method_id == "browser" {
        let expires = stored.get("expires").and_then(|v| v.as_i64()).unwrap_or(0);
        if expires > now_ms() {
            return Ok(stored.clone());
        }
        return Err("Poe API key expired. Log in with Poe again.".into());
    }
    if integration_id == "snowflake-cortex" && method_id == "browser" {
        return snowflake_refresh_value(stored).await;
    }
    if integration_id == "litellm" && method_id == "browser" {
        return litellm_renew_value(stored).await;
    }
    if integration_id == "gitlab" && method_id == "pkce" {
        return gitlab_refresh_value(stored).await;
    }
    if integration_id == "google-ai-plan" && method_id == "google" {
        return google_refresh_value(stored).await;
    }
    if integration_id == "openai" && method_id == "chatgpt-token-sharing" {
        return chatgpt_refresh_value(root, stored).await;
    }
    if integration_id == "openai" && (method_id == "chatgpt-browser" || method_id == "chatgpt-headless") {
        return codex_refresh_value(method_id, stored).await;
    }
    Err(format!("No builtin refresh for {integration_id}:{method_id}"))
}

const GOOGLE_AI_PLAN_CLIENT_ID: &str = "680186431664-n77kagmc2shlutibutg718vdv027dpl1.apps.googleusercontent.com";
const GOOGLE_AI_PLAN_CLIENT_SECRET: &str = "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";
const GOOGLE_AI_PLAN_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_AI_PLAN_REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const GOOGLE_AI_PLAN_QUOTA_SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";
const GOOGLE_AI_PLAN_CALLBACK_PATH: &str = "/oauth2callback";
const GOOGLE_AI_PLAN_RECONSENT_KEY: &str = "google-ai-plan-reconsent";

fn google_token_url() -> String {
    // Probe seam mirroring the other builtin issuers; TS pins
    // Google's endpoint.
    match std::env::var("OPENCODE_GOOGLE_TOKEN_URL") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_owned(),
        _ => GOOGLE_AI_PLAN_TOKEN_URL.to_owned(),
    }
}

fn google_revoke_url() -> String {
    match std::env::var("OPENCODE_GOOGLE_REVOKE_URL") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_owned(),
        _ => GOOGLE_AI_PLAN_REVOKE_URL.to_owned(),
    }
}

fn google_auth_url() -> String {
    match std::env::var("OPENCODE_GOOGLE_AUTH_URL") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_owned(),
        _ => "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
    }
}

/// TS `ctx.storage` reconsent flag, kept in process memory keyed by
/// location root (the preview's plugin storage is likewise
/// process-local; TS persists it per location).
fn google_reconsent() -> &'static std::sync::Mutex<std::collections::HashMap<String, bool>> {
    static RECONSENT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> =
        std::sync::OnceLock::new();
    RECONSENT.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn google_reconsent_get(root: &str) -> bool {
    google_reconsent().lock().map(|guard| guard.get(root).copied().unwrap_or(false)).unwrap_or(false)
}

fn google_reconsent_set(root: &str, value: bool) {
    if let Ok(mut guard) = google_reconsent().lock() {
        guard.insert(root.to_owned(), value);
    }
}

fn gob64(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn gunb64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(text).ok()
}

/// Builds the PKCS8 DER ring accepts for a P-256 keypair from its
/// scalar `d` and public point (SEC1 ECPrivateKey inside the
/// id-ecPublicKey/prime256v1 wrapper — the layout ring emits).
fn google_pkcs8_from_parts(d: &[u8], x: &[u8], y: &[u8]) -> Option<Vec<u8>> {
    if d.len() != 32 || x.len() != 32 || y.len() != 32 {
        return None;
    }
    // PrivateKeyInfo { version 0, alg id-ecPublicKey+prime256v1,
    // OCTET STRING( ECPrivateKey { version 1, OCTET STRING d,
    // [0] OID prime256v1, [1] BIT STRING uncompressed point } ) }
    // — the encoding ring emits (verified against its own output).
    let mut der = vec![
        0x30, 0x81, 0x87, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
        0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x6d, 0x30, 0x6b, 0x02, 0x01, 0x01, 0x04, 0x20,
    ];
    der.extend_from_slice(d);
    // ring omits the SEC1 `[0]` parameters (they are in the outer
    // AlgorithmIdentifier): `[1] BIT STRING uncompressed point`.
    der.extend_from_slice(&[0xa1, 0x44, 0x03, 0x42, 0x00, 0x04]);
    der.extend_from_slice(x);
    der.extend_from_slice(y);
    Some(der)
}

/// Generates a P-256 device key (TS `OauthDPoP.key`): a fresh
/// ring keypair, keeping only the JWK members a proof needs.
fn google_dpop_keygen() -> Result<GoogleDpopKey, String> {
    use ring::signature::KeyPair as _;
    let rng = ring::rand::SystemRandom::new();
    let doc = ring::signature::EcdsaKeyPair::generate_pkcs8(&ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
        .map_err(|error| error.to_string())?;
    let pair = ring::signature::EcdsaKeyPair::from_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        doc.as_ref(),
        &rng,
    )
    .map_err(|error| error.to_string())?;
    let pkcs8 = doc.as_ref();
    // The SEC1 private scalar sits directly after its OCTET STRING
    // header (`04 20` + 32 bytes) inside the emitted PKCS8.
    let at =
        pkcs8.windows(2).position(|window| window == [0x04, 0x20]).ok_or_else(|| "Invalid generated key".to_owned())?;
    let d = pkcs8.get(at + 2..at + 34).ok_or_else(|| "Invalid generated key".to_owned())?;
    let point = pair.public_key().as_ref();
    if point.len() != 65 || point[0] != 4 {
        return Err("Invalid generated key".into());
    }
    Ok(GoogleDpopKey { x: gob64(&point[1..33]), y: gob64(&point[33..65]), d: gob64(d) })
}

/// Decodes a persisted `dpopKey` (TS `OauthDPoP.Key` decode).
fn google_dpop_key_from(value: Option<&serde_json::Value>) -> Option<GoogleDpopKey> {
    let key = value?.as_object()?;
    let field = |name: &str| key.get(name).and_then(|v| v.as_str()).map(ToOwned::to_owned);
    if field("kty").as_deref() != Some("EC") || field("crv").as_deref() != Some("P-256") {
        return None;
    }
    Some(GoogleDpopKey { x: field("x")?, y: field("y")?, d: field("d")? })
}

/// Signs a DPoP proof for a POST to `url` (TS `OauthDPoP.proof`:
/// header `{typ, alg, jwk}` with public members only, claims
/// `{jti, htm, htu, iat, nonce?}`, ES256 over the JWS signing input).
fn google_dpop_proof(
    key: &GoogleDpopKey,
    url: &str,
    jti: &str,
    iat: i64,
    nonce: Option<&str>,
) -> Result<String, String> {
    use ring::signature::KeyPair as _;
    let header = serde_json::json!({
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": { "kty": "EC", "crv": "P-256", "x": key.x, "y": key.y },
    });
    let target = opencode_api_types::js::parse_url(url).map_err(|error| error.to_string())?;
    let mut claims = serde_json::Map::new();
    claims.insert("jti".into(), serde_json::json!(jti));
    claims.insert("htm".into(), serde_json::json!("POST"));
    claims
        .insert("htu".into(), serde_json::json!(format!("{}{}", target.origin().ascii_serialization(), target.path())));
    claims.insert("iat".into(), serde_json::json!(iat));
    if let Some(nonce) = nonce.filter(|value| !value.is_empty()) {
        claims.insert("nonce".into(), serde_json::json!(nonce));
    }
    let signing = format!(
        "{}.{}",
        gob64(serde_json::to_string(&header).unwrap_or_default().as_bytes()),
        gob64(serde_json::to_string(&serde_json::Value::Object(claims)).unwrap_or_default().as_bytes())
    );
    let d_bytes = gunb64(&key.d).ok_or_else(|| "Invalid DPoP key".to_owned())?;
    if d_bytes.len() != 32 {
        return Err("Invalid DPoP key".into());
    }
    let x = gunb64(&key.x).ok_or_else(|| "Invalid DPoP key".to_owned())?;
    let y = gunb64(&key.y).ok_or_else(|| "Invalid DPoP key".to_owned())?;
    let pkcs8 = google_pkcs8_from_parts(&d_bytes, &x, &y).ok_or_else(|| "Invalid DPoP key".to_owned())?;
    let pair = ring::signature::EcdsaKeyPair::from_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &pkcs8,
        &ring::rand::SystemRandom::new(),
    )
    .map_err(|error| error.to_string())?;
    let signature =
        pair.sign(&ring::rand::SystemRandom::new(), signing.as_bytes()).map_err(|error| error.to_string())?;
    Ok(format!("{signing}.{}", gob64(signature.as_ref())))
}

struct GooglePost {
    status: u16,
    tokens: Option<serde_json::Value>,
    error: Option<String>,
    nonce: Option<String>,
    server_time: Option<i64>,
}

/// TS `post`: form POST to the token endpoint with a DPoP proof
/// header; never throws for HTTP errors — the caller reads
/// `error`/`tokens`. Transport failure is the connection error.
async fn google_post(
    form: &[(&str, &str)],
    key: &GoogleDpopKey,
    jti: &str,
    iat: i64,
    nonce: Option<&str>,
) -> Result<GooglePost, String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let url = google_token_url();
    let proof = google_dpop_proof(key, &url, jti, iat, nonce)?;
    let mut params: Vec<(&str, &str)> = form.to_vec();
    params.push(("client_id", GOOGLE_AI_PLAN_CLIENT_ID));
    params.push(("client_secret", GOOGLE_AI_PLAN_CLIENT_SECRET));
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("content-type".to_owned(), "application/x-www-form-urlencoded".to_owned());
    headers.insert("user-agent".to_owned(), oauth_user_agent());
    headers.insert("dpop".to_owned(), proof);
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params.iter().copied()).finish();
    let request = opencode_ai::transport::HttpRequest {
        method: "POST".to_owned(),
        url: url.clone(),
        headers,
        body: Some(Bytes::from(body)),
    };
    let response = transport
        .send(request)
        .await
        .map_err(|_| "Couldn't reach Google. Check your connection and try again.".to_owned())?;
    let status = response.status;
    let nonce_header = response.headers.get("dpop-nonce").cloned();
    let date_header = response.headers.get("date").cloned();
    let mut bytes = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(
            &chunk.map_err(|_| "Couldn't reach Google. Check your connection and try again.".to_owned())?,
        );
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    let error = value.get("error").and_then(|v| v.as_str()).map(ToOwned::to_owned);
    let tokens = (status == 200).then_some(value);
    let server_time = date_header.and_then(|date| {
        // HTTP-date parse via the transport header's IMF-fixdate shape.
        parse_http_date_seconds(&date)
    });
    Ok(GooglePost { status, tokens, error, nonce: nonce_header, server_time })
}

fn parse_http_date_seconds(date: &str) -> Option<i64> {
    // IMF-fixdate: "Wed, 21 Oct 2015 07:28:00 GMT"
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = date.split_whitespace().collect();
    if parts.len() != 6 {
        return None;
    }
    let day: i64 = parts[1].parse().ok()?;
    let month = months.iter().position(|name| *name == parts[2])? as i64 + 1;
    let year: i64 = parts[3].parse().ok()?;
    let time: Vec<i64> = parts[4].split(':').map(|part| part.parse().unwrap_or(0)).collect();
    if time.len() != 3 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + time[0] * 3_600 + time[1] * 60 + time[2])
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Howard Hinnant's algorithm.
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = (year - era * 400) as i64;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn google_callback_error(params: &std::collections::HashMap<String, String>) -> Option<String> {
    if params.get("error").map(String::as_str) == Some("access_denied") {
        return Some("Google sign-in was cancelled.".into());
    }
    if params.contains_key("error") {
        return Some("Google sign-in didn't finish. Try again.".into());
    }
    match params.get("code") {
        Some(code) if !code.trim().is_empty() => None,
        _ => Some("Missing authorization code".into()),
    }
}

fn google_is_cancelled(params: &std::collections::HashMap<String, String>) -> bool {
    params.get("error").map(String::as_str) == Some("access_denied")
}

struct GoogleFlow {
    url: String,
    instructions: String,
    notice: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>>,
    server: tokio::task::AbortHandle,
}

async fn google_authorize(root: &str) -> Result<GoogleFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let reconsent = google_reconsent_get(root);
    let nonce = oauth_random_state();
    let key = google_dpop_keygen()?;
    let verifier = oauth_random_state();
    let challenge = gob64(digest(&SHA256, verifier.as_bytes()).as_ref());
    let state = oauth_random_state();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}{GOOGLE_AI_PLAN_CALLBACK_PATH}");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::Google { nonce: nonce.clone(), key: key.clone(), root: root.to_owned() },
    });
    let listener_state = state.clone();
    let listener_sender = sender.clone();
    let listener_held = held.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let held = listener_held.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != GOOGLE_AI_PLAN_CALLBACK_PATH {
                    let _ = socket
                        .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                // `ignoreStateMismatch`: a stray request must not end the sign-in.
                if params.get("state").map(String::as_str) != Some(expected_state.as_str()) {
                    let _ = socket
                        .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 17\r\nconnection: close\r\n\r\nInvalid OAuth state")
                        .await;
                    return;
                }
                if let Some(message) = google_callback_error(&params) {
                    let page = if google_is_cancelled(&params) {
                        oauth_callback_page("cancelled", "Google AI Ultra plan", None)
                    } else {
                        oauth_callback_page("error", "Google AI Ultra plan", Some(&message))
                    };
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(message));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                let accepted = {
                    let mut guard = sender.lock().await;
                    match guard.take() {
                        Some(sender) => {
                            let _ = sender.send(Ok(code));
                            true
                        }
                        None => false,
                    }
                };
                if !accepted {
                    let _ = socket
                        .write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 31\r\nconnection: close\r\n\r\nOAuth callback already received")
                        .await;
                    return;
                }
                *held.lock().await = Some(socket);
            });
        }
    });
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("client_id", GOOGLE_AI_PLAN_CLIENT_ID)
        .append_pair("redirect_uri", &redirect)
        .append_pair("response_type", "code")
        .append_pair("scope", &format!("openid email profile {GOOGLE_AI_PLAN_QUOTA_SCOPE}"))
        .append_pair("access_type", "offline")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        .append_pair("nonce", &nonce);
    if reconsent {
        query.append_pair("prompt", "consent");
    }
    Ok(GoogleFlow {
        url: format!("{}?{}", google_auth_url(), query.finish()),
        instructions: "Complete Google sign-in in your browser.".into(),
        notice: "Requests on your Google AI Ultra plan follow Google's Unpaid Services Terms: Google logs prompts, code and responses to improve its models, including through human review. https://ai.google.dev/gemini-api/terms#unpaid-services".into(),
        pending,
        receiver,
        held,
        server: server.abort_handle(),
    })
}

/// TS `signIn` + the immediate refresh (one-shot DPoP binding).
async fn google_sign_in(code: &str, pending: &PkcePending) -> Result<serde_json::Value, String> {
    let PkceKind::Google { nonce, key, root } = &pending.kind else {
        return Err("Invalid Google sign-in state".into());
    };
    let jti = gob64(ring::digest::digest(&ring::digest::SHA256, code.as_bytes()).as_ref());
    let result = google_post(
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", pending.verifier.as_str()),
            ("redirect_uri", pending.redirect.as_str()),
        ],
        key,
        &jti,
        now_ms() / 1000,
        None,
    )
    .await?;
    let Some(tokens) = &result.tokens else {
        return Err(format!(
            "Google sign-in failed: {}",
            result.error.as_deref().unwrap_or(&format!("HTTP {}", result.status))
        ));
    };
    let refresh_token = tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default();
    if refresh_token.is_empty() {
        google_reconsent_set(root, true);
        return Err("Google didn't return a refresh token. Sign in again to approve access.".into());
    }
    let id_token = tokens.get("id_token").and_then(|v| v.as_str()).unwrap_or_default();
    if id_token.is_empty() {
        return Err("Google didn't return the expected tokens. Sign in again.".into());
    }
    let scope = tokens.get("scope").and_then(|v| v.as_str()).unwrap_or_default();
    if !scope.split(' ').any(|item| item == GOOGLE_AI_PLAN_QUOTA_SCOPE) {
        return Err("Google didn't grant access to your plan. Sign in again and approve access.".into());
    }
    let now = now_ms();
    let claims = id_token
        .split('.')
        .nth(1)
        .and_then(gunb64)
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let claims_ok = claims.as_ref().is_some_and(|claims| {
        let iss = claims.get("iss").and_then(|v| v.as_str()).unwrap_or_default();
        let aud = claims.get("aud").and_then(|v| v.as_str()).unwrap_or_default();
        let exp = claims.get("exp").and_then(|v| v.as_i64()).unwrap_or(0);
        let token_nonce = claims.get("nonce").and_then(|v| v.as_str()).unwrap_or_default();
        claims.get("sub").and_then(|v| v.as_str()).is_some_and(|sub| !sub.is_empty())
            && ["https://accounts.google.com", "accounts.google.com"].contains(&iss)
            && aud == GOOGLE_AI_PLAN_CLIENT_ID
            && token_nonce == nonce.as_str()
            && exp * 1000 >= now - 60_000
    });
    if !claims_ok {
        return Err("Google returned an unexpected identity. Sign in again.".into());
    }
    let claims = claims.unwrap_or(serde_json::Value::Null);
    let email = claims.get("email").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).map(ToOwned::to_owned);
    let sub = claims.get("sub").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let expires_in = tokens.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(0);
    let access = tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
    let mut metadata = serde_json::Map::new();
    if let Some(email) = &email {
        metadata.insert("email".into(), serde_json::json!(email));
    }
    metadata.insert("sub".into(), serde_json::json!(sub));
    metadata.insert(
        "dpopKey".into(),
        serde_json::json!({ "kty": "EC", "crv": "P-256", "x": key.x, "y": key.y, "d": key.d }),
    );
    let seed = serde_json::json!({
        "type": "oauth",
        "methodID": "google",
        "access": access,
        "refresh": refresh_token,
        "expires": now + expires_in * 1000,
        "metadata": serde_json::Value::Object(metadata),
    });
    let credential = google_refresh_value(&seed).await?;
    google_reconsent_set(root, false);
    Ok(credential)
}

async fn google_poll(
    mut flow: GoogleFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    use tokio::io::AsyncWriteExt as _;
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok(code)) => {
                        let exchanged = google_sign_in(&code, &flow.pending).await;
                        if let Ok(mut held) = flow.held.try_lock()
                            && let Some(mut socket) = held.take()
                        {
                            let (status, page) = match &exchanged {
                                Ok(_) => (200, oauth_callback_page("success", "Google AI Ultra plan", None)),
                                Err(message) => (400, oauth_callback_page("error", "Google AI Ultra plan", Some(message))),
                            };
                            let reason = if status == 200 { "OK" } else { "Bad Request" };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                page.len(),
                                page
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        exchanged
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

/// TS Google AI Plan `refresh`: DPoP-bound refresh_token grant with
/// the two single-retry recoveries (stale nonce via
/// `use_dpop_nonce`, clock skew via `invalid_dpop_proof` + server
/// `Date`). `invalid_grant`/`unauthorized_client` are final.
pub(super) async fn google_refresh_value(stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    use ring::digest::{SHA256, digest};
    let metadata = stored.get("metadata");
    let Some(key) = metadata.and_then(|m| google_dpop_key_from(m.get("dpopKey"))) else {
        return Err("Sign in again to keep using your Google AI Ultra plan.".into());
    };
    let sub_ok = metadata.and_then(|m| m.get("sub")).and_then(|v| v.as_str()).is_some_and(|sub| !sub.is_empty());
    if !sub_ok {
        return Err("Sign in again to keep using your Google AI Ultra plan.".into());
    }
    let refresh_token = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let form: [(&str, &str); 2] = [("grant_type", "refresh_token"), ("refresh_token", refresh_token)];
    let mut proof_nonce = metadata
        .and_then(|m| m.get("dpopNonce"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned);
    let mut proof_iat: Option<i64> = None;
    let mut result = google_post(
        &form,
        &key,
        &gob64(digest(&SHA256, oauth_random_state().as_bytes()).as_ref()),
        now_ms() / 1000,
        proof_nonce.as_deref(),
    )
    .await?;
    for _retry in 0..2 {
        if result.error.as_deref() == Some("use_dpop_nonce")
            && let Some(nonce) = &result.nonce
            && proof_nonce.as_deref() != Some(nonce.as_str())
        {
            proof_nonce = Some(nonce.clone());
        } else if result.error.as_deref() == Some("invalid_dpop_proof")
            && proof_iat.is_none()
            && let Some(server_time) = result.server_time
        {
            proof_iat = Some(server_time);
        } else {
            break;
        }
        result = google_post(
            &form,
            &key,
            &gob64(digest(&SHA256, oauth_random_state().as_bytes()).as_ref()),
            proof_iat.unwrap_or_else(|| now_ms() / 1000),
            proof_nonce.as_deref(),
        )
        .await?;
    }
    if matches!(result.error.as_deref(), Some("invalid_grant") | Some("unauthorized_client")) {
        return Err("Your Google AI Ultra plan sign-in expired. Run /connect to sign in with Google again.".into());
    }
    let Some(tokens) = &result.tokens else {
        return Err(format!(
            "Google sign-in failed: {}",
            result.error.as_deref().unwrap_or(&format!("HTTP {}", result.status))
        ));
    };
    let access = tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default();
    let refresh =
        tokens.get("refresh_token").and_then(|v| v.as_str()).filter(|v| !v.is_empty()).unwrap_or(refresh_token);
    let expires_in = tokens.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(0);
    let mut metadata_out = metadata.cloned().unwrap_or(serde_json::Value::Null);
    let final_nonce = result.nonce.clone().or_else(|| proof_nonce.clone());
    match &mut metadata_out {
        serde_json::Value::Object(map) => match final_nonce {
            Some(nonce) => {
                map.insert("dpopNonce".into(), serde_json::json!(nonce));
            }
            None => {
                map.remove("dpopNonce");
            }
        },
        _ => {}
    }
    Ok(serde_json::json!({
        "type": "oauth",
        "methodID": "google",
        "access": access,
        "refresh": refresh,
        "expires": now_ms() + expires_in * 1000,
        "metadata": metadata_out,
    }))
}

/// TS Google AI Plan `revoke`: plain form POST of the refresh token
/// (no DPoP proof). The caller applies TS's 5s timeout.
pub(super) async fn google_revoke_value(stored: &serde_json::Value) -> Result<(), String> {
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let (status, _) = http_form_json(&google_revoke_url(), &[("token", refresh)]).await?;
    if status != 200 {
        return Err(format!("Google revoke failed: HTTP {status}"));
    }
    Ok(())
}

const CHATGPT_ISSUER: &str = "https://auth.openai.com";
const CHATGPT_REGISTRATION_CLIENT_ID: &str = "dynamic_agent_client";
const CHATGPT_TOKEN_SHARING_SCOPE: &str = "chatgpt.tokens.use.direct";
const CHATGPT_RESOURCE: &str = "https://api.openai.com/v1";
const CHATGPT_CLIENT_ID_KEY: &str = "chatgpt-agent-host-id";
const CHATGPT_EXPIRED_KEY: &str = "chatgpt-expired-clients";

fn chatgpt_issuer() -> String {
    // Probe seam mirroring the other builtin issuers; TS pins auth.openai.com.
    match std::env::var("OPENCODE_CHATGPT_ISSUER") {
        Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_owned(),
        _ => CHATGPT_ISSUER.to_owned(),
    }
}

/// Process-local per-location ChatGPT state (TS `ctx.storage` plus
/// the plugin's in-memory active credential): the agent host id,
/// the expired-client list, and the active oauth credential the
/// reconnect decision reads.
#[derive(Default)]
struct ChatgptState {
    host_id: Option<String>,
    expired: Vec<String>,
    active: Option<serde_json::Value>,
}

fn chatgpt_states() -> &'static std::sync::Mutex<std::collections::HashMap<String, ChatgptState>> {
    static STATES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, ChatgptState>>> =
        std::sync::OnceLock::new();
    STATES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn chatgpt_state_update<R>(root: &str, f: impl FnOnce(&mut ChatgptState) -> R) -> R {
    let mut guard = chatgpt_states().lock().expect("chatgpt states poisoned");
    f(guard.entry(root.to_owned()).or_default())
}

fn chatgpt_host_id(root: &str) -> String {
    chatgpt_state_update(root, |state| {
        if state.host_id.is_none() {
            state.host_id = Some(format!("urn:uuid:{}", uuid_v4()));
        }
        state.host_id.clone().unwrap_or_default()
    })
}

fn uuid_v4() -> String {
    let bytes = gunb64(&oauth_random_state()).unwrap_or_default();
    let mut b = [0u8; 16];
    for (i, byte) in bytes.iter().take(16).enumerate() {
        b[i] = *byte;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn chatgpt_expired_clients(root: &str) -> Vec<String> {
    chatgpt_state_update(root, |state| state.expired.clone())
}

fn chatgpt_metadata_client_id(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(|v| v.get("metadata"))
        .and_then(|m| m.get("clientID"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(ToOwned::to_owned)
}

/// TS `credential(tokens, metadata)`: scopes come from the token
/// response when present, else the previous metadata's.
fn chatgpt_credential_json(
    tokens: &serde_json::Value,
    client_id: &str,
    email: Option<&str>,
    prior: Option<&serde_json::Value>,
) -> serde_json::Value {
    let scopes: Vec<String> = tokens
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|scope| scope.split(' ').filter(|item| !item.is_empty()).map(ToOwned::to_owned).collect())
        .unwrap_or_else(|| {
            prior
                .and_then(|m| m.get("scopes"))
                .and_then(|v| v.as_array())
                .map(|items| items.iter().filter_map(|v| v.as_str()).map(ToOwned::to_owned).collect())
                .unwrap_or_default()
        });
    let mut metadata = serde_json::Map::new();
    metadata.insert("clientID".into(), serde_json::json!(client_id));
    metadata.insert("scopes".into(), serde_json::json!(scopes));
    if let Some(email) = email.filter(|v| !v.is_empty()) {
        metadata.insert("email".into(), serde_json::json!(email));
    }
    serde_json::json!({
        "type": "oauth",
        "methodID": "chatgpt-token-sharing",
        "refresh": tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "access": tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "expires": now_ms() + tokens.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600) * 1000,
        "metadata": serde_json::Value::Object(metadata),
    })
}

/// TS `request`: ok → JSON tokens; a decodeError `invalid_grant`
/// with `rejected` → the sign-in-expired message; anything else
/// `Request failed: {status}`.
async fn chatgpt_token_request(
    url: &str,
    params: &[(&str, &str)],
    rejected: Option<&str>,
) -> Result<serde_json::Value, String> {
    let (status, value) = http_form_json(url, params).await?;
    if (200..300).contains(&(status as usize)) {
        return Ok(value);
    }
    if let Some(message) = rejected
        && value.get("error").and_then(|v| v.as_str()) == Some("invalid_grant")
    {
        return Err(message.to_owned());
    }
    Err(format!("Request failed: {status}"))
}

fn chatgpt_jwks_key(jwks: &serde_json::Value, kid: &str) -> Option<Vec<u8>> {
    // RS256 verification key as DER RSAPublicKey rebuilt from the
    // JWK's RSA modulus/exponent (the form ring's RSA verifier takes).
    let keys = jwks.get("keys").and_then(|v| v.as_array())?;
    let jwk = keys.iter().find(|key| key.get("kid").and_then(|v| v.as_str()) == Some(kid))?;
    if jwk.get("kty").and_then(|v| v.as_str()) != Some("RSA") {
        return None;
    }
    let n = gunb64(jwk.get("n").and_then(|v| v.as_str())?)?;
    let e = gunb64(jwk.get("e").and_then(|v| v.as_str())?)?;
    if n.is_empty() || e.is_empty() || n.len() > 512 {
        return None;
    }
    // RSAPublicKey ::= SEQUENCE { modulus INTEGER, exponent INTEGER }
    fn der_int(bytes: &[u8]) -> Vec<u8> {
        let trimmed: &[u8] = {
            let mut start = 0;
            while start < bytes.len().saturating_sub(1) && bytes[start] == 0 {
                start += 1;
            }
            &bytes[start..]
        };
        let mut body = Vec::with_capacity(trimmed.len() + 1);
        if trimmed.first().is_some_and(|byte| byte & 0x80 != 0) {
            body.push(0);
        }
        body.extend_from_slice(trimmed);
        let mut out = vec![0x02];
        if body.len() < 128 {
            out.push(body.len() as u8);
        } else if body.len() < 256 {
            out.push(0x81);
            out.push(body.len() as u8);
        } else {
            out.push(0x82);
            out.push((body.len() >> 8) as u8);
            out.push(body.len() as u8);
        }
        out.extend_from_slice(&body);
        out
    }
    // RSAPublicKey ::= SEQUENCE { modulus INTEGER, exponent INTEGER }
    // — the raw form ring's RSA verification algorithms expect.
    let mut body = der_int(&n);
    body.extend_from_slice(&der_int(&e));
    let mut out = vec![0x30];
    if body.len() < 128 {
        out.push(body.len() as u8);
    } else if body.len() < 256 {
        out.push(0x81);
        out.push(body.len() as u8);
    } else {
        out.push(0x82);
        out.push((body.len() >> 8) as u8);
        out.push(body.len() as u8);
    }
    out.extend_from_slice(&body);
    Some(out)
}

/// TS `verifyIDToken`: RS256 against the issuer JWKS, claims
/// iss==issuer, aud==clientID, nonce match, sub non-empty.
async fn chatgpt_verify_id_token(token: &str, client_id: &str, nonce: &str) -> Result<Option<String>, String> {
    let invalid = || "ChatGPT sign-in returned an invalid ID token.".to_owned();
    let (header_b64, payload_b64, signature_b64) = {
        let mut parts = token.split('.');
        (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default())
    };
    let header: serde_json::Value =
        serde_json::from_slice(&gunb64(header_b64).ok_or_else(invalid)?).map_err(|_| invalid())?;
    let payload: serde_json::Value =
        serde_json::from_slice(&gunb64(payload_b64).ok_or_else(invalid)?).map_err(|_| invalid())?;
    if header.get("alg").and_then(|v| v.as_str()) != Some("RS256") {
        return Err(invalid());
    }
    let kid = header.get("kid").and_then(|v| v.as_str()).unwrap_or_default();
    let jwks_url = format!("{}/.well-known/jwks.json", chatgpt_issuer());
    let (status, jwks) = http_json_status("GET", &jwks_url, None, &[]).await.map_err(|_| invalid())?;
    if status >= 400 {
        return Err(invalid());
    }
    let rsapublic = chatgpt_jwks_key(&jwks, kid).ok_or_else(invalid)?;
    let signature = gunb64(signature_b64).ok_or_else(invalid)?;
    let signing = format!("{header_b64}.{payload_b64}");
    let verified = ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, &rsapublic)
        .verify(signing.as_bytes(), &signature)
        .is_ok();
    let sub = payload.get("sub").and_then(|v| v.as_str()).unwrap_or_default();
    let claims_ok = payload.get("iss").and_then(|v| v.as_str()) == Some(CHATGPT_ISSUER)
        && payload.get("aud").and_then(|v| v.as_str()) == Some(client_id)
        && payload.get("nonce").and_then(|v| v.as_str()) == Some(nonce)
        && !sub.trim().is_empty()
        && payload.get("exp").and_then(|v| v.as_i64()).is_some_and(|exp| exp * 1000 > now_ms());
    if !verified || !claims_ok {
        return Err(invalid());
    }
    Ok(payload.get("email").and_then(|v| v.as_str()).map(ToOwned::to_owned))
}

struct ChatgptFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<(String, Option<String>), String>>,
    held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>>,
    server: tokio::task::AbortHandle,
}

async fn chatgpt_authorize(root: &str) -> Result<ChatgptFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let host_id = chatgpt_host_id(root);
    let verifier = oauth_random_state();
    let challenge = gob64(digest(&SHA256, verifier.as_bytes()).as_ref());
    let state = oauth_random_state();
    let nonce = oauth_random_state();
    // Reconnect decision: the active credential's client is reused
    // only when that client is on the expired list (TS plugin state).
    let (saved_id, reconnect_email) = {
        let active = chatgpt_state_update(root, |state| state.active.clone());
        let expired = chatgpt_expired_clients(root);
        match active.as_ref().and_then(|value| chatgpt_metadata_client_id(Some(value))) {
            Some(client_id) if expired.contains(&client_id) => {
                let email = active
                    .as_ref()
                    .and_then(|v| v.get("metadata"))
                    .and_then(|m| m.get("email"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned);
                (Some(client_id), email)
            }
            _ => (None, None),
        }
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/auth/callback");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<(String, Option<String>), String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let held: std::sync::Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        std::sync::Arc::new(tokio::sync::Mutex::new(None));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: std::sync::Arc::new(tokio::sync::Mutex::new(None)),
        kind: PkceKind::ChatgptSharing {
            nonce: nonce.clone(),
            saved_id: saved_id.clone(),
            root: root.to_owned(),
            sender: sender.clone(),
        },
    });
    let listener_state = state.clone();
    let listener_sender = sender.clone();
    let listener_held = held.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let held = listener_held.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != "/auth/callback" {
                    let _ = socket
                        .write_all(
                            format!(
                                "HTTP/1.1 404 Not Found\r\ncontent-length: {}\r\nconnection: close\r\n\r\nNot found",
                                "Not found".len()
                            )
                            .as_bytes(),
                        )
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let error_param =
                    params.get("error_description").filter(|v| !v.is_empty()).or_else(|| params.get("error"));
                if let Some(error) = error_param.cloned() {
                    // TS: error fails the login even on state mismatch;
                    // the page shape follows access_denied+state.
                    let cancelled = params.get("state").map(String::as_str) == Some(expected_state.as_str())
                        && params.get("error").map(String::as_str) == Some("access_denied");
                    let page = if cancelled {
                        oauth_callback_page("cancelled", "ChatGPT", None)
                    } else {
                        oauth_callback_page("error", "ChatGPT", Some(&error))
                    };
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(error));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                if code.is_empty() || params.get("state").map(String::as_str) != Some(expected_state.as_str()) {
                    let message = if code.is_empty() { "Missing authorization code" } else { "Invalid OAuth state" };
                    let page = oauth_callback_page("error", "ChatGPT", Some(message));
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(message.into()));
                    }
                    return;
                }
                let client_id = params.get("client_id").filter(|v| !v.is_empty()).cloned();
                let accepted = {
                    let mut guard = sender.lock().await;
                    match guard.take() {
                        Some(sender) => {
                            let _ = sender.send(Ok((code, client_id)));
                            true
                        }
                        None => false,
                    }
                };
                if !accepted {
                    let _ = socket
                        .write_all(b"HTTP/1.1 409 Conflict\r\ncontent-length: 31\r\nconnection: close\r\n\r\nOAuth callback already received")
                        .await;
                    return;
                }
                *held.lock().await = Some(socket);
            });
        }
    });
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("client_id", saved_id.as_deref().unwrap_or(CHATGPT_REGISTRATION_CLIENT_ID))
        .append_pair("ext_agent_host_id", &host_id);
    if saved_id.is_none() {
        query.append_pair("agent_name_hint", "OpenCode");
    }
    if let Some(email) = &reconnect_email {
        query.append_pair("login_hint", email);
    }
    query
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &redirect)
        .append_pair(
            "scope",
            &format!("openid profile email offline_access resource.invoke {CHATGPT_TOKEN_SHARING_SCOPE}"),
        )
        .append_pair("resource", CHATGPT_RESOURCE)
        .append_pair("state", &state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &challenge);
    Ok(ChatgptFlow {
        url: format!("{}/api/accounts/authorize?{}", chatgpt_issuer(), query.finish()),
        instructions: "Complete authorization in your browser. This window will close automatically.".into(),
        pending,
        receiver,
        held,
        server: server.abort_handle(),
    })
}

async fn chatgpt_sign_in(
    code: &str,
    callback_client_id: Option<String>,
    pending: &PkcePending,
) -> Result<serde_json::Value, String> {
    let PkceKind::ChatgptSharing { nonce, saved_id, root, .. } = &pending.kind else {
        return Err("Invalid ChatGPT sign-in state".into());
    };
    if let (Some(saved), Some(returned)) = (saved_id.as_deref(), callback_client_id.as_deref())
        && returned != saved
    {
        return Err("ChatGPT returned a different client than this connection. Connect again.".into());
    }
    let client_id = saved_id.clone().or(callback_client_id);
    let Some(client_id) = client_id.filter(|v| !v.is_empty()) else {
        return Err("ChatGPT sign-in did not return a client ID. Connect again.".into());
    };
    let tokens = chatgpt_token_request(
        &format!("{}/api/accounts/oauth/token", chatgpt_issuer()),
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id.as_str()),
            ("code", code),
            ("code_verifier", pending.verifier.as_str()),
            ("redirect_uri", pending.redirect.as_str()),
            ("resource", CHATGPT_RESOURCE),
        ],
        None,
    )
    .await?;
    let scope = tokens.get("scope").and_then(|v| v.as_str()).unwrap_or_default();
    if !scope.split(' ').any(|item| item == CHATGPT_TOKEN_SHARING_SCOPE) {
        return Err("ChatGPT sign-in finished without token sharing. Sign in again and allow token sharing, or connect OpenAI with an API key.".into());
    }
    let id_token = tokens.get("id_token").and_then(|v| v.as_str()).unwrap_or_default();
    if id_token.is_empty() {
        return Err("ChatGPT sign-in did not return an ID token.".into());
    }
    let email = chatgpt_verify_id_token(id_token, &client_id, nonce).await?;
    chatgpt_state_update(root, |state| {
        state.expired.retain(|id| id != &client_id);
    });
    let credential = chatgpt_credential_json(&tokens, &client_id, email.as_deref(), None);
    chatgpt_state_update(root, |state| {
        state.active = Some(credential.clone());
    });
    Ok(credential)
}

async fn chatgpt_poll(
    mut flow: ChatgptFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    use tokio::io::AsyncWriteExt as _;
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok((code, client_id))) => {
                        let exchanged = chatgpt_sign_in(&code, client_id, &flow.pending).await;
                        if let Ok(mut held) = flow.held.try_lock()
                            && let Some(mut socket) = held.take()
                        {
                            let (status, page) = match &exchanged {
                                Ok(_) => (200, oauth_callback_page("success", "ChatGPT", None)),
                                Err(message) => (400, oauth_callback_page("error", "ChatGPT", Some(message))),
                            };
                            let reason = if status == 200 { "OK" } else { "Bad Request" };
                            let response = format!(
                                "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                                page.len(),
                                page
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                        }
                        exchanged
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

/// TS ChatGPT `refresh`: refresh_token grant with the registered
/// client; `invalid_grant` becomes the sign-in-expired text and
/// records the client on the expired list (TS `tapError`).
pub(super) async fn chatgpt_refresh_value(root: &str, stored: &serde_json::Value) -> Result<serde_json::Value, String> {
    let metadata = stored.get("metadata");
    let Some(client_id) = chatgpt_metadata_client_id(Some(stored)) else {
        return Err("This ChatGPT connection has no registered client ID. Connect again.".into());
    };
    let refresh_existing = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let tokens = chatgpt_token_request(
        &format!("{}/api/accounts/oauth/token", chatgpt_issuer()),
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id.as_str()),
            ("refresh_token", refresh_existing),
            ("resource", CHATGPT_RESOURCE),
        ],
        Some("This ChatGPT sign-in has expired or was revoked. Connect again."),
    )
    .await
    .map_err(|error| {
        if error == "This ChatGPT sign-in has expired or was revoked. Connect again." {
            chatgpt_state_update(root, |state| {
                if !state.expired.contains(&client_id) {
                    state.expired.push(client_id.clone());
                }
            });
        }
        error
    })?;
    let prior_metadata = metadata.cloned();
    let email = prior_metadata.as_ref().and_then(|m| m.get("email")).and_then(|v| v.as_str()).map(ToOwned::to_owned);
    Ok(chatgpt_credential_json(&tokens, &client_id, email.as_deref(), prior_metadata.as_ref()))
}

/// TS ChatGPT `revoke`: posts the refresh token to the revoke
/// endpoint; missing client metadata fails before any HTTP. The
/// caller applies TS's 5s timeout.
pub(super) async fn chatgpt_revoke_value(stored: &serde_json::Value) -> Result<(), String> {
    let Some(client_id) = chatgpt_metadata_client_id(Some(stored)) else {
        return Err("This ChatGPT connection has no registered client ID.".into());
    };
    let refresh = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let (status, _) = http_form_json(
        &format!("{}/api/accounts/oauth/revoke", chatgpt_issuer()),
        &[("token", refresh), ("token_type_hint", "refresh_token"), ("client_id", client_id.as_str())],
    )
    .await?;
    if !(200..300).contains(&(status as usize)) {
        return Err(format!("Revocation failed: {status}"));
    }
    Ok(())
}

const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_CALLBACK_PORT: u16 = 1455;
const CODEX_CALLBACK_FALLBACK_PORT: u16 = 1457;

fn codex_callback_ports() -> (u16, u16) {
    // Probe seam mirroring the other builtin loopbacks; TS pins
    // 1455 with the 1457 fallback.
    let parse = |name: &str, fallback: u16| {
        std::env::var(name).ok().and_then(|value| value.trim().parse::<u16>().ok()).unwrap_or(fallback)
    };
    (
        parse("OPENCODE_CODEX_CALLBACK_PORT", CODEX_CALLBACK_PORT),
        parse("OPENCODE_CODEX_CALLBACK_FALLBACK_PORT", CODEX_CALLBACK_FALLBACK_PORT),
    )
}

fn codex_extract_account_id(tokens: &serde_json::Value) -> Option<String> {
    let claim = |token_field: &str| -> Option<String> {
        let token = tokens.get(token_field).and_then(|v| v.as_str())?;
        let payload_b64 = token.split('.').nth(1)?;
        let payload: serde_json::Value = serde_json::from_slice(&gunb64(payload_b64)?).ok()?;
        payload
            .get("chatgpt_account_id")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .or_else(|| {
                payload
                    .get("https://api.openai.com/auth")
                    .and_then(|auth| auth.get("chatgpt_account_id"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
            })
            .or_else(|| {
                payload
                    .get("organizations")
                    .and_then(|v| v.as_array())
                    .and_then(|orgs| orgs.first())
                    .and_then(|org| org.get("id"))
                    .and_then(|v| v.as_str())
                    .map(ToOwned::to_owned)
            })
    };
    claim("id_token").or_else(|| claim("access_token"))
}

fn codex_credential_json(method_id: &str, tokens: &serde_json::Value) -> serde_json::Value {
    let mut credential = serde_json::json!({
        "type": "oauth",
        "methodID": method_id,
        "refresh": tokens.get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "access": tokens.get("access_token").and_then(|v| v.as_str()).unwrap_or_default(),
        "expires": now_ms() + tokens.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(3600) * 1000,
    });
    if let Some(account_id) = codex_extract_account_id(tokens) {
        credential["metadata"] = serde_json::json!({ "accountID": account_id });
    }
    credential
}

async fn codex_exchange(code: &str, redirect: &str, verifier: &str) -> Result<serde_json::Value, String> {
    chatgpt_token_request(
        &format!("{}/oauth/token", chatgpt_issuer()),
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", CODEX_CLIENT_ID),
            ("code_verifier", verifier),
        ],
        None,
    )
    .await
}

/// TS legacy Codex `refresh` (shared by browser/headless): refresh
/// grant with the fixed Codex client; metadata falls back to the
/// stored value when the fresh credential has none.
pub(super) async fn codex_refresh_value(
    method_id: &str,
    stored: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let refresh_existing = stored.get("refresh").and_then(|v| v.as_str()).unwrap_or_default();
    let tokens = chatgpt_token_request(
        &format!("{}/oauth/token", chatgpt_issuer()),
        &[("grant_type", "refresh_token"), ("refresh_token", refresh_existing), ("client_id", CODEX_CLIENT_ID)],
        None,
    )
    .await?;
    let mut credential = codex_credential_json(method_id, &tokens);
    if credential.get("metadata").is_none_or(|m| m.is_null())
        && let Some(metadata) = stored.get("metadata").filter(|m| !m.is_null())
    {
        credential["metadata"] = metadata.clone();
    }
    Ok(credential)
}

struct CodexBrowserFlow {
    url: String,
    instructions: String,
    pending: std::sync::Arc<PkcePending>,
    receiver: tokio::sync::oneshot::Receiver<Result<String, String>>,
    server: tokio::task::AbortHandle,
}

/// TS legacy browser bind dance: 1455, then cancel-occupant +
/// 10 retries, then the 1457 fallback with the same retries.
async fn codex_bind_with_retries(
    pool: &[u16],
    attempts: usize,
    delay_ms: u64,
) -> Result<tokio::net::TcpListener, String> {
    let mut last_error: Option<std::io::Error> = None;
    for port in pool {
        for attempt in 0..attempts {
            match tokio::net::TcpListener::bind(("127.0.0.1", *port)).await {
                Ok(listener) => return Ok(listener),
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                    last_error = Some(error);
                    if attempt == 0 && *port == pool[0] {
                        // TS cancels the occupant once before retrying the
                        // preferred port (GET /cancel, 2s timeout, ignored).
                        codex_cancel_occupant(*port).await;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Err(last_error.map_or_else(
        || "OpenAI browser login ports are unavailable".to_owned(),
        |_| {
            format!(
                "OpenAI browser login needs local port {} or {}, but both are already in use. Stop the processes using those ports or choose Codex device code (legacy), then try again.",
                pool.first().copied().unwrap_or(CODEX_CALLBACK_PORT),
                pool.get(1).copied().unwrap_or(CODEX_CALLBACK_FALLBACK_PORT)
            )
        },
    ))
}

async fn codex_cancel_occupant(port: u16) {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let request = opencode_ai::transport::HttpRequest {
        method: "GET".to_owned(),
        url: format!("http://127.0.0.1:{port}/cancel"),
        headers: std::collections::BTreeMap::new(),
        body: None,
    };
    let sent = tokio::time::timeout(std::time::Duration::from_secs(2), transport.send(request)).await;
    if let Ok(Ok(mut response)) = sent {
        while response.body.next().await.is_some() {}
    }
}

async fn codex_browser_authorize() -> Result<CodexBrowserFlow, String> {
    use ring::digest::{SHA256, digest};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let verifier = oauth_random_state();
    let challenge = gob64(digest(&SHA256, verifier.as_bytes()).as_ref());
    let state = oauth_random_state();
    let (primary, fallback) = codex_callback_ports();
    let listener = codex_bind_with_retries(&[primary, fallback], 10, 200).await?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/auth/callback");
    let (sender, receiver) = tokio::sync::oneshot::channel::<Result<String, String>>();
    let sender = std::sync::Arc::new(tokio::sync::Mutex::new(Some(sender)));
    let pending = std::sync::Arc::new(PkcePending {
        verifier: verifier.clone(),
        redirect: redirect.clone(),
        state: state.clone(),
        sender: sender.clone(),
        kind: PkceKind::CodexBrowser,
    });
    let listener_state = state.clone();
    let listener_sender = sender.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { break };
            let sender = listener_sender.clone();
            let expected_state = listener_state.clone();
            tokio::spawn(async move {
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end = loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                            if buf.len() > 64 * 1024 {
                                return;
                            }
                        }
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let target = parts.next().unwrap_or_default().to_owned();
                let (path, query) = match target.split_once('?') {
                    Some((path, query)) => (path.to_owned(), query.to_owned()),
                    None => (target.clone(), String::new()),
                };
                if method != "GET" || path != "/auth/callback" {
                    let _ = socket
                        .write_all(
                            format!(
                                "HTTP/1.1 404 Not Found\r\ncontent-length: {}\r\nconnection: close\r\n\r\nNot found",
                                "Not found".len()
                            )
                            .as_bytes(),
                        )
                        .await;
                    return;
                }
                let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let error_param =
                    params.get("error_description").filter(|v| !v.is_empty()).or_else(|| params.get("error"));
                if let Some(error) = error_param.cloned() {
                    // TS: error fails the login (state-checked page only).
                    let cancelled = params.get("state").map(String::as_str) == Some(expected_state.as_str())
                        && params.get("error").map(String::as_str) == Some("access_denied");
                    let page = if cancelled {
                        oauth_callback_page("cancelled", "ChatGPT", None)
                    } else {
                        oauth_callback_page("error", "ChatGPT", Some(&error))
                    };
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(error));
                    }
                    return;
                }
                let code = params.get("code").cloned().unwrap_or_default();
                if code.is_empty() || params.get("state").map(String::as_str) != Some(expected_state.as_str()) {
                    let message = if code.is_empty() { "Missing authorization code" } else { "Invalid OAuth state" };
                    let page = oauth_callback_page("error", "ChatGPT", Some(message));
                    let response = format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        page.len(),
                        page
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    if let Some(sender) = sender.lock().await.take() {
                        let _ = sender.send(Err(message.into()));
                    }
                    return;
                }
                // Legacy browser answers success immediately (no hold).
                let page = oauth_callback_page("success", "ChatGPT", None);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    page.len(),
                    page
                );
                let _ = socket.write_all(response.as_bytes()).await;
                if let Some(sender) = sender.lock().await.take() {
                    let _ = sender.send(Ok(code));
                }
            });
        }
    });
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("response_type", "code")
        .append_pair("client_id", CODEX_CLIENT_ID)
        .append_pair("redirect_uri", &redirect)
        .append_pair("scope", "openid profile email offline_access")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("id_token_add_organizations", "true")
        .append_pair("codex_cli_simplified_flow", "true")
        .append_pair("state", &state)
        .append_pair("originator", "opencode")
        .finish();
    Ok(CodexBrowserFlow {
        url: format!("{}/oauth/authorize?{query}", chatgpt_issuer()),
        instructions: "Complete authorization in your browser. This window will close automatically.".into(),
        pending,
        receiver,
        server: server.abort_handle(),
    })
}

async fn codex_browser_poll(
    mut flow: CodexBrowserFlow,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    loop {
        tokio::select! {
            result = &mut flow.receiver => {
                flow.server.abort();
                return match result {
                    Ok(Ok(code)) => {
                        let tokens = codex_exchange(&code, &flow.pending.redirect, &flow.pending.verifier).await?;
                        Ok(codex_credential_json("chatgpt-browser", &tokens))
                    }
                    Ok(Err(message)) => Err(message),
                    Err(_) => Err("cancelled".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    flow.server.abort();
                    return Err("cancelled".into());
                }
            }
        }
    }
}

struct CodexDevice {
    device_auth_id: String,
    user_code: String,
    interval_ms: u64,
}

async fn codex_device_authorize() -> Result<CodexDevice, String> {
    let (status, value) = http_json_status(
        "POST",
        &format!("{}/api/accounts/deviceauth/usercode", chatgpt_issuer()),
        Some(&serde_json::json!({ "client_id": CODEX_CLIENT_ID })),
        &[],
    )
    .await?;
    if status >= 400 {
        return Err(format!("Request failed: {status}"));
    }
    let interval_secs =
        value.get("interval").and_then(|v| v.as_str()).and_then(|text| text.parse::<i64>().ok()).unwrap_or(5).max(1);
    Ok(CodexDevice {
        device_auth_id: value.get("device_auth_id").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        user_code: value.get("user_code").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        interval_ms: (interval_secs as u64) * 1000,
    })
}

async fn codex_device_poll(
    device: CodexDevice,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<serde_json::Value, String> {
    let mut wait_ms = device.interval_ms;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let (status, value) = http_json_status(
            "POST",
            &format!("{}/api/accounts/deviceauth/token", chatgpt_issuer()),
            Some(&serde_json::json!({
                "device_auth_id": device.device_auth_id,
                "user_code": device.user_code,
            })),
            &[],
        )
        .await?;
        if (200..300).contains(&(status as usize)) {
            let authorization_code = value.get("authorization_code").and_then(|v| v.as_str()).unwrap_or_default();
            let verifier = value.get("code_verifier").and_then(|v| v.as_str()).unwrap_or_default();
            let tokens =
                codex_exchange(authorization_code, &format!("{}/deviceauth/callback", chatgpt_issuer()), verifier)
                    .await?;
            return Ok(codex_credential_json("chatgpt-headless", &tokens));
        }
        if status != 403 && status != 404 {
            return Err(format!("Device authorization failed: {status}"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(wait_ms + 3000)).await;
        let _ = &mut wait_ms;
    }
}

fn release_oauth_authorization(owner: Option<std::sync::Arc<super::pluginexec::LoadedPlugin>>, key: Option<String>) {
    let (Some(owner), Some(key)) = (owner, key) else {
        return;
    };
    match super::pluginexec::host_runtime() {
        Ok(runtime) => {
            runtime.spawn(async move {
                if let Err(message) = owner.call_integration_release(&key).await {
                    log::debug!("oauth authorization release failed: {message}");
                }
            });
        }
        Err(message) => log::warn!("oauth authorization release runtime failed: {message}"),
    }
}

fn ensure_oauth_scrubber(runtime: &tokio::runtime::Handle) {
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            scrub_oauth(now_ms());
        }
    });
}

fn claim_oauth_settlement(attempt_id: &str) -> bool {
    scrub_oauth(now_ms());
    let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
    match guard.get_mut(attempt_id) {
        Some(attempt) if attempt.state == AttemptState::Pending && !attempt.settling => {
            attempt.settling = true;
            true
        }
        _ => false,
    }
}

fn complete_oauth_settlement(attempt_id: &str) {
    let released = {
        let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        match guard.get_mut(attempt_id) {
            Some(attempt) if attempt.state == AttemptState::Pending && attempt.settling => {
                attempt.state = AttemptState::Complete;
                attempt.remove_at = Some(now_ms() + TERMINAL_RETENTION_MS);
                (attempt.plugin_owner.clone(), attempt.plugin_key.clone())
            }
            _ => (None, None),
        }
    };
    release_oauth_authorization(released.0, released.1);
}

fn settle_oauth_failed(attempt_id: &str, message: String) {
    scrub_oauth(now_ms());
    let now = now_ms();
    let released = {
        let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        match guard.get_mut(attempt_id) {
            Some(attempt) if attempt.state == AttemptState::Pending => {
                attempt.state = AttemptState::Failed(message);
                attempt.remove_at = Some(now + TERMINAL_RETENTION_MS);
                (attempt.plugin_owner.clone(), attempt.plugin_key.clone())
            }
            _ => (None, None),
        }
    };
    release_oauth_authorization(released.0, released.1);
}

enum BuiltinOAuthConnectError {
    Authorization(String),
    Unexpected(String),
}

/// Builtin OAuth connect shared by the HTTP route and the plugin host.
async fn oauth_connect_builtin(
    id: &str,
    method_id: &str,
    answer: serde_json::Map<String, serde_json::Value>,
    label: Option<String>,
    root: &str,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<opencode_api_types::IntegrationAttempt, BuiltinOAuthConnectError> {
    // Builtin device authorizes executed in Rust (same HTTP calls
    // as TS): opencode's and xAI's. Other builtin oauth authorizes
    // (browser loopbacks, PKCE against third parties) are recorded
    // limits and keep the opaque not-found above.
    enum DeviceFlow {
        Opencode { server: String, grant: DeviceGrant },
        Xai { device: XaiDevice },
        Copilot { device: CopilotDevice },
        DigitalOcean { flow: DigitalOceanFlow },
        Poe { flow: PoeFlow },
        Snowflake { flow: SnowflakeFlow },
        Litellm { flow: LitellmFlow },
        Gitlab { flow: GitlabFlow },
        Google { flow: GoogleFlow },
        ChatgptSharing { flow: ChatgptFlow },
        CodexBrowser { flow: CodexBrowserFlow },
        CodexHeadless { device: CodexDevice },
    }
    let flow = if id == "opencode" && method_id == "device" {
        let grant = match opencode_device_authorize(&answer).await {
            Ok(grant) => grant,
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        };
        let server = answer
            .get("server")
            .and_then(|value| value.as_str())
            .unwrap_or(OPENCODE_DEFAULT_SERVER)
            .trim_end_matches('/')
            .to_owned();
        DeviceFlow::Opencode { server, grant }
    } else if id == "xai" && method_id == "device" {
        match xai_device_authorize().await {
            Ok(device) => DeviceFlow::Xai { device },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "github-copilot" && method_id == "device" {
        match copilot_device_authorize(&answer).await {
            Ok(device) => DeviceFlow::Copilot { device },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "digitalocean" && method_id == "browser" {
        match digitalocean_authorize().await {
            Ok(flow) => DeviceFlow::DigitalOcean { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "poe" && method_id == "browser" {
        match poe_authorize().await {
            Ok(flow) => DeviceFlow::Poe { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "snowflake-cortex" && method_id == "browser" {
        match snowflake_authorize(&answer).await {
            Ok(flow) => DeviceFlow::Snowflake { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "litellm" && method_id == "browser" {
        let entries = super::startup::entries_for(&root).await.unwrap_or_default();
        match litellm_authorize(&answer, litellm_configured_root(&entries)).await {
            Ok(flow) => DeviceFlow::Litellm { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "gitlab" && method_id == "pkce" {
        match gitlab_authorize(&answer).await {
            Ok(flow) => DeviceFlow::Gitlab { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "google-ai-plan" && method_id == "google" {
        match google_authorize(&root).await {
            Ok(flow) => DeviceFlow::Google { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "openai" && method_id == "chatgpt-token-sharing" {
        match chatgpt_authorize(&root).await {
            Ok(flow) => DeviceFlow::ChatgptSharing { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "openai" && method_id == "chatgpt-browser" {
        match codex_browser_authorize().await {
            Ok(flow) => DeviceFlow::CodexBrowser { flow },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else if id == "openai" && method_id == "chatgpt-headless" {
        match codex_device_authorize().await {
            Ok(device) => DeviceFlow::CodexHeadless { device },
            Err(message) => return Err(BuiltinOAuthConnectError::Authorization(message)),
        }
    } else {
        return Err(BuiltinOAuthConnectError::Unexpected(format!("OAuth method not found: {id}/{method_id}")));
    };
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (url, instructions, poll, pkce_pending, notice): (
        String,
        String,
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>>,
        Option<std::sync::Arc<PkcePending>>,
        Option<String>,
    ) = match flow {
        DeviceFlow::Opencode { server, grant } => {
            let instructions = format!("Enter code: {}", grant.user_code);
            let url = grant.verification_url.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { opencode_device_poll(server, grant, poll_cancelled).await });
            (url, instructions, future, None, None)
        }
        DeviceFlow::Xai { device } => {
            let url = device.verification_uri_complete.clone().unwrap_or_else(|| device.verification_uri.clone());
            let instructions =
                format!("Open {} on any device and enter code: {}", device.verification_uri, device.user_code);
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { xai_device_poll(device, poll_cancelled).await });
            (url, instructions, future, None, None)
        }
        DeviceFlow::Copilot { device } => {
            let url = device.verification_uri.clone();
            let instructions = format!("Enter code: {}", device.user_code);
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { copilot_device_poll(device, poll_cancelled).await });
            (url, instructions, future, None, None)
        }
        DeviceFlow::DigitalOcean { flow } => {
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { digitalocean_poll(flow, poll_cancelled).await });
            (url, instructions, future, None, None)
        }
        DeviceFlow::Poe { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { poe_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::Snowflake { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { snowflake_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::Litellm { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { litellm_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::Gitlab { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { gitlab_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::Google { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let notice = flow.notice.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { google_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), Some(notice))
        }
        DeviceFlow::ChatgptSharing { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { chatgpt_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::CodexBrowser { flow } => {
            let pending = flow.pending.clone();
            let url = flow.url.clone();
            let instructions = flow.instructions.clone();
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { codex_browser_poll(flow, poll_cancelled).await });
            (url, instructions, future, Some(pending), None)
        }
        DeviceFlow::CodexHeadless { device } => {
            let url = format!("{}/codex/device", chatgpt_issuer());
            let instructions = format!("Enter code: {}", device.user_code);
            let poll_cancelled = cancelled.clone();
            let future = Box::pin(async move { codex_device_poll(device, poll_cancelled).await });
            (url, instructions, future, None, None)
        }
    };
    let attempt_id = format!("con_{}", opencode_api::id::ascending());
    let created = now_ms();
    let expires = created + ATTEMPT_LIFETIME_MS;
    let has_submit = pkce_pending.is_some();
    {
        let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        guard.insert(
            attempt_id.clone(),
            OauthAttempt {
                integration_id: id.to_owned(),
                method_id: method_id.to_owned(),
                label: label.clone(),
                state: AttemptState::Pending,
                created,
                expires,
                remove_at: None,
                completing: true,
                settling: false,
                mode_code: false,
                cancelled: cancelled.clone(),
                plugin_key: None,
                plugin_owner: None,
                has_submit: pkce_pending.is_some(),
                pkce: pkce_pending,
            },
        );
    }
    let store_clone = store.clone();
    let bus_clone = bus.clone();
    let poll_attempt_id = attempt_id.clone();
    let poll_integration_id = id.to_owned();
    let poll_label = label.clone();
    let poll_root = root.to_owned();
    let runtime = super::pluginexec::host_runtime().map_err(BuiltinOAuthConnectError::Unexpected)?;
    ensure_oauth_scrubber(&runtime);
    runtime.spawn(async move {
        let outcome = poll.await;
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        match outcome {
            Ok(value) => {
                if !claim_oauth_settlement(&poll_attempt_id) {
                    return;
                }
                let Some(info) = catalog_integration(&poll_integration_id, &poll_root, &store_clone).await else {
                    settle_oauth_failed(&poll_attempt_id, format!("Integration not found: {poll_integration_id}"));
                    return;
                };
                match create_connection_credential(&bus_clone, &store_clone, &info, poll_label, value).await {
                    Ok(_) => complete_oauth_settlement(&poll_attempt_id),
                    Err(error) => settle_oauth_failed(&poll_attempt_id, error.to_string()),
                }
            }
            Err(message) => settle_oauth_failed(&poll_attempt_id, message),
        }
    });
    Ok(opencode_api_types::IntegrationAttempt {
        attempt_id: attempt_id.into(),
        url,
        instructions,
        mode: opencode_api_types::IntegrationAttemptMode::Auto,
        paste: has_submit.then_some(true),
        notice,
        time: attempt_time(created, expires),
    })
}

async fn oauth_connect(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match read_connect_input(body).await? {
        Ok(input) => input,
        Err(reply) => return Ok(reply),
    };
    match located(query, directory, store, "integration oauth connect").await? {
        Ok((location_ref, root)) => {
            let Some(integration) = catalog_integration(id, &root, store).await else {
                // TS dies here (no integration check in the handler).
                return super::unexpected(
                    "integration oauth connect",
                    std::io::Error::other(format!(
                        "OAuth method not found: {id}/{}",
                        input.method_id.clone().unwrap_or_default()
                    )),
                );
            };
            let method_id = input.method_id.clone().unwrap_or_default();
            let method = integration
                .methods
                .iter()
                .find(|method| method.tag() == "oauth" && method.id() == Some(method_id.as_str()));
            let Some(method) = method else {
                return super::unexpected(
                    "integration oauth connect",
                    std::io::Error::other(format!("OAuth method not found: {id}/{method_id}")),
                );
            };
            let form = match method {
                IntegrationMethod::Oauth(oauth) => oauth.form.clone(),
                _ => None,
            };
            let answer = answer_object(&input.answer);
            if let Some(invalid) = answer_error(form.as_deref(), &answer, None) {
                return authorization_error(&invalid);
            }
            // Plugin-registered authorize (TS `implementations.get(id).authorize`):
            // executed in the owning plugin's JS session via the bridge; the
            // live authorization object stays there under its key.
            if let Some(owner) = super::pluginexec::integration_authorize_owner(&root, id, &method_id).await {
                return match oauth_connect_plugin(
                    id,
                    &method_id,
                    &root,
                    &owner,
                    serde_json::Value::Object(answer),
                    input.label.clone(),
                    store,
                    bus,
                )
                .await
                {
                    Ok(attempt) => json(
                        StatusCode::OK,
                        opencode_api_types::IntegrationOauthConnectOutput { location: location_ref, data: attempt },
                    ),
                    Err(message) => authorization_error(&message),
                };
            }
            return match oauth_connect_builtin(id, &method_id, answer, input.label.clone(), &root, store, bus).await {
                Ok(attempt) => json(
                    StatusCode::OK,
                    opencode_api_types::IntegrationOauthConnectOutput { location: location_ref, data: attempt },
                ),
                Err(BuiltinOAuthConnectError::Authorization(message)) => authorization_error(&message),
                Err(BuiltinOAuthConnectError::Unexpected(message)) => {
                    super::unexpected("integration oauth connect", std::io::Error::other(message))
                }
            };
        }
        Err(reply) => Ok(reply),
    }
}

/// Validates a plugin OAuth method and its form before `authorize` runs.
pub(super) async fn validate_plugin_oauth(
    id: &str,
    method_id: &str,
    answer: Option<serde_json::Value>,
    root: &str,
    store: &Store,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let Some(integration) = catalog_integration(id, root, store).await else {
        return Err(format!("OAuth method not found: {id}/{method_id}"));
    };
    let method = integration.methods.iter().find(|method| method.tag() == "oauth" && method.id() == Some(method_id));
    let Some(method) = method else {
        return Err(format!("OAuth method not found: {id}/{method_id}"));
    };
    let form = match method {
        IntegrationMethod::Oauth(oauth) => oauth.form.clone(),
        _ => None,
    };
    let answer = answer_object(&answer);
    if let Some(invalid) = answer_error(form.as_deref(), &answer, None) {
        return Err(invalid);
    }
    Ok(answer)
}

/// Typed OAuth connect used by the plugin host. Plugin implementations run
/// through their owning session; builtins share the HTTP implementation.
pub(super) async fn oauth_connect_plugin_typed(
    id: &str,
    method_id: &str,
    answer: Option<serde_json::Value>,
    label: Option<String>,
    root: &str,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<opencode_api_types::IntegrationAttempt, String> {
    let answer = validate_plugin_oauth(id, method_id, answer, root, store).await?;
    if let Some(owner) = super::pluginexec::integration_authorize_owner(root, id, method_id).await {
        return oauth_connect_plugin(id, method_id, root, &owner, serde_json::Value::Object(answer), label, store, bus)
            .await;
    }
    oauth_connect_builtin(id, method_id, answer, label, root, store, bus).await.map_err(|error| match error {
        BuiltinOAuthConnectError::Authorization(message) | BuiltinOAuthConnectError::Unexpected(message) => message,
    })
}

/// Plugin-owned oauth connect: authorize runs in the plugin session; for
/// `auto` the callback settles in the background (TS forks it into the
/// attempt scope), for `code` the attempt waits for `complete`.
pub(super) async fn oauth_connect_plugin(
    id: &str,
    method_id: &str,
    root: &str,
    owner: &std::sync::Arc<super::pluginexec::LoadedPlugin>,
    answer: serde_json::Value,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<opencode_api_types::IntegrationAttempt, String> {
    let key = format!("{id}:{method_id}");
    let authorization = owner.call_integration_authorize(&key, answer).await?;
    oauth_connect_plugin_authorized(id, method_id, root, owner, authorization, label, store, bus).await
}

/// Registers an authorization produced in the owning plugin session. Keeping
/// this separate from `authorize` lets same-plugin commands avoid re-entering
/// their busy psychoscript session through Rust.
#[allow(clippy::too_many_arguments)]
pub(super) async fn oauth_connect_plugin_authorized(
    id: &str,
    method_id: &str,
    root: &str,
    owner: &std::sync::Arc<super::pluginexec::LoadedPlugin>,
    authorization: serde_json::Value,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<opencode_api_types::IntegrationAttempt, String> {
    let key = authorization
        .get("authorizationKey")
        .and_then(|value| value.as_str())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{id}:{method_id}"));
    let mode_code = authorization.get("mode").and_then(|v| v.as_str()) == Some("code");
    let has_submit = authorization.get("hasSubmit").and_then(|v| v.as_bool()).unwrap_or(false);
    let attempt_id = format!("con_{}", opencode_api::id::ascending());
    let created = now_ms();
    let expires = authorization.get("expiresAt").and_then(|v| v.as_i64()).unwrap_or(created + ATTEMPT_LIFETIME_MS);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        guard.insert(
            attempt_id.clone(),
            OauthAttempt {
                integration_id: id.to_owned(),
                method_id: method_id.to_owned(),
                label: label.clone(),
                state: AttemptState::Pending,
                created,
                expires,
                remove_at: None,
                completing: !mode_code,
                settling: false,
                mode_code,
                cancelled: cancelled.clone(),
                plugin_key: Some(key.clone()),
                plugin_owner: Some(owner.clone()),
                has_submit,
                pkce: None,
            },
        );
    }
    let runtime = super::pluginexec::host_runtime()?;
    ensure_oauth_scrubber(&runtime);
    if !mode_code {
        let poll_attempt_id = attempt_id.clone();
        let poll_integration_id = id.to_owned();
        let poll_root = root.to_owned();
        let poll_label = label.clone();
        let poll_key = key.clone();
        let owner_clone = owner.clone();
        let store_clone = store.clone();
        let bus_clone = bus.clone();
        runtime.spawn(async move {
            // Poll without blocking the session: a concurrent `submit` (or
            // `cancel`) must be able to enter it while the callback pends.
            let outcome = loop {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                match owner_clone.call_integration_poll(&poll_key).await {
                    Ok(watch) if watch.get("settled").and_then(|v| v.as_bool()) == Some(true) => {
                        break match watch.get("error").and_then(|v| v.as_str()) {
                            Some(message) => Err(message.to_owned()),
                            None => Ok(watch.get("value").cloned().unwrap_or(serde_json::Value::Null)),
                        };
                    }
                    Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                    Err(message) => break Err(message),
                }
            };
            if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            match outcome {
                Ok(value) => {
                    settle_oauth_credential(
                        &poll_attempt_id,
                        &poll_integration_id,
                        &poll_root,
                        &poll_label,
                        &owner_clone,
                        &poll_key,
                        value,
                        &store_clone,
                        &bus_clone,
                    )
                    .await;
                }
                Err(message) => settle_oauth_failed(&poll_attempt_id, message),
            }
        });
    }
    let mut attempt = opencode_api_types::IntegrationAttempt {
        attempt_id: attempt_id.into(),
        url: authorization.get("url").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        instructions: authorization.get("instructions").and_then(|v| v.as_str()).unwrap_or_default().to_owned(),
        mode: if mode_code {
            opencode_api_types::IntegrationAttemptMode::Code
        } else {
            opencode_api_types::IntegrationAttemptMode::Auto
        },
        paste: None,
        notice: authorization.get("notice").and_then(|v| v.as_str()).map(ToOwned::to_owned),
        time: attempt_time(created, expires),
    };
    if !mode_code && has_submit {
        attempt.paste = Some(true);
    }
    Ok(attempt)
}

/// TS `settle` success path: claim the pending attempt, derive the label
/// (`implementation.label(credential)` when defined), persist the OAuth
/// credential, and record completion. A failed callback settles `failed`
/// with the cause message (handled by callers).
#[allow(clippy::too_many_arguments)]
async fn settle_oauth_credential(
    attempt_id: &str,
    integration_id: &str,
    root: &str,
    label: &Option<String>,
    owner: &std::sync::Arc<super::pluginexec::LoadedPlugin>,
    key: &str,
    credential: serde_json::Value,
    store: &Store,
    bus: &super::event_bus::EventBus,
) {
    if !claim_oauth_settlement(attempt_id) {
        return;
    }
    let derived = if label.is_some() {
        None
    } else {
        match owner.call_integration_label(key, credential.clone()).await {
            Ok(derived) => derived,
            Err(message) => {
                settle_oauth_failed(attempt_id, message);
                return;
            }
        }
    };
    let Some(info) = catalog_integration(integration_id, root, store).await else {
        settle_oauth_failed(attempt_id, format!("Integration not found: {integration_id}"));
        return;
    };
    match create_connection_credential(bus, store, &info, label.clone().or(derived), credential).await {
        Ok(_) => complete_oauth_settlement(attempt_id),
        Err(error) => settle_oauth_failed(attempt_id, error.to_string()),
    }
}

/// Typed oauth-status core shared by HTTP and the plugin host.
pub(super) async fn oauth_status_typed(
    id: &str,
    attempt_id: &str,
    root: &str,
    store: &Store,
) -> Result<opencode_api_types::IntegrationAttemptStatus, String> {
    if catalog_integration(id, root, store).await.is_none() {
        return Err(format!("Integration not found: {id}"));
    }
    scrub_oauth(now_ms());
    let guard = oauth_attempts().lock().expect("oauth attempts poisoned");
    let Some(attempt) = guard.get(attempt_id).filter(|item| item.integration_id == id) else {
        return Err("Integration.AttemptNotFound".to_owned());
    };
    let time = attempt_time(attempt.created, attempt.expires);
    Ok(match &attempt.state {
        AttemptState::Pending => {
            opencode_api_types::IntegrationAttemptStatus::Pending(opencode_api_types::IntegrationAttemptStatusPending {
                status: tag::Pending,
                time,
            })
        }
        AttemptState::Complete => opencode_api_types::IntegrationAttemptStatus::Complete(
            opencode_api_types::IntegrationAttemptStatusComplete { status: tag::Complete, time },
        ),
        AttemptState::Failed(message) => {
            opencode_api_types::IntegrationAttemptStatus::Failed(opencode_api_types::IntegrationAttemptStatusFailed {
                status: tag::Failed,
                message: message.clone(),
                time,
            })
        }
        AttemptState::Expired => {
            opencode_api_types::IntegrationAttemptStatus::Expired(opencode_api_types::IntegrationAttemptStatusExpired {
                status: tag::Expired,
                time,
            })
        }
    })
}

async fn oauth_status(
    id: &str,
    attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration oauth status").await? {
        Ok((location_ref, root)) => {
            if catalog_integration(id, &root, store).await.is_none() {
                return not_found(id);
            }
            scrub_oauth(now_ms());
            let guard = oauth_attempts().lock().expect("oauth attempts poisoned");
            let Some(attempt) = guard.get(attempt_id).filter(|item| item.integration_id == id) else {
                return attempt_not_found(id, attempt_id, "OAuth");
            };
            let time = attempt_time(attempt.created, attempt.expires);
            let status = match &attempt.state {
                AttemptState::Pending => opencode_api_types::IntegrationAttemptStatus::Pending(
                    opencode_api_types::IntegrationAttemptStatusPending { status: tag::Pending, time },
                ),
                AttemptState::Complete => opencode_api_types::IntegrationAttemptStatus::Complete(
                    opencode_api_types::IntegrationAttemptStatusComplete { status: tag::Complete, time },
                ),
                AttemptState::Failed(message) => opencode_api_types::IntegrationAttemptStatus::Failed(
                    opencode_api_types::IntegrationAttemptStatusFailed {
                        status: tag::Failed,
                        message: message.clone(),
                        time,
                    },
                ),
                AttemptState::Expired => opencode_api_types::IntegrationAttemptStatus::Expired(
                    opencode_api_types::IntegrationAttemptStatusExpired { status: tag::Expired, time },
                ),
            };
            json(
                StatusCode::OK,
                opencode_api_types::IntegrationOauthStatusOutput { location: location_ref, data: status },
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// Typed `oauth complete` core shared by HTTP and the plugin host.
/// `Err` carries the TS message (code-required is tagged
/// `integration_code_required: …` for the HTTP mapping).
pub(super) async fn oauth_complete_typed(
    id: &str,
    attempt_id: &str,
    code: Option<String>,
    root: &str,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<(), String> {
    if catalog_integration(id, root, store).await.is_none() {
        return Err(format!("Integration not found: {id}"));
    }
    scrub_oauth(now_ms());
    let snapshot = {
        let guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        guard.get(attempt_id).filter(|item| item.integration_id == id).map(|attempt| {
            (
                attempt.state.clone(),
                attempt.mode_code,
                attempt.completing,
                attempt.plugin_key.clone(),
                attempt.plugin_owner.clone(),
                attempt.label.clone(),
                attempt.has_submit,
                attempt.pkce.clone(),
            )
        })
    };
    let Some((state, mode_code, completing, plugin_key, plugin_owner, label, has_submit, poe_pending)) = snapshot
    else {
        return Err("Integration.AttemptNotFound".to_owned());
    };
    if state != AttemptState::Pending {
        return Ok(());
    }
    // Builtin Google pasted redirect (TS `flow.submit` with
    // `ignoreStateMismatch`): a stale/mismatched state only
    // rejects this paste; Google's callbackError decides the rest.
    if !mode_code
        && let (Some(pending), Some(pasted)) = (poe_pending.clone(), code.clone())
        && matches!(pending.kind, PkceKind::Google { .. })
    {
        let parsed = opencode_api_types::js::parse_url(pasted.trim());
        let params: std::collections::HashMap<String, String> = match &parsed {
            Ok(url) => url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
            Err(_) => return Err("Paste the full URL from the browser's address bar".to_owned()),
        };
        if params.get("state").map(String::as_str) != Some(pending.state.as_str()) {
            return Err("This URL belongs to a different sign-in".to_owned());
        }
        if let Some(message) = google_callback_error(&params) {
            if params.contains_key("error") {
                if let Some(sender) = pending.sender.lock().await.take() {
                    let _ = sender.send(Err(message));
                }
                return Ok(());
            }
            return Err("The URL does not contain an authorization code".to_owned());
        }
        let code = params.get("code").cloned().unwrap_or_default();
        if let Some(sender) = pending.sender.lock().await.take() {
            let _ = sender.send(Ok(code));
        }
        return Ok(());
    }
    // Builtin ChatGPT pasted redirect (TS custom handler +
    // `OauthRedirect.submit`): the `client_id` callback param
    // rides along; a provider error fails the login even here.
    if !mode_code
        && let (Some(pending), Some(pasted)) = (poe_pending.clone(), code.clone())
        && let PkceKind::ChatgptSharing { sender: chatgpt_sender, .. } = &pending.kind
    {
        let parsed = opencode_api_types::js::parse_url(pasted.trim());
        let params: std::collections::HashMap<String, String> = match &parsed {
            Ok(url) => url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
            Err(_) => return Err("Paste the full URL from the browser's address bar".to_owned()),
        };
        if params.get("state").map(String::as_str) != Some(pending.state.as_str()) {
            return Err("This URL belongs to a different sign-in".to_owned());
        }
        if let Some(detail) = params
            .get("error_description")
            .filter(|value| !value.is_empty())
            .or_else(|| params.get("error").filter(|value| !value.is_empty()))
            .cloned()
        {
            if let Some(sender) = chatgpt_sender.lock().await.take() {
                let _ = sender.send(Err(detail));
            }
            return Ok(());
        }
        if !params.contains_key("code") {
            return Err("The URL does not contain an authorization code".to_owned());
        }
        let code = params.get("code").cloned().unwrap_or_default();
        let client_id = params.get("client_id").filter(|v| !v.is_empty()).cloned();
        if let Some(sender) = chatgpt_sender.lock().await.take() {
            let _ = sender.send(Ok((code, client_id)));
        }
        return Ok(());
    }
    // Builtin Poe pasted redirect (TS `flow.submit`): parse like
    // `OauthRedirect.pasted`, then Poe's callbackError decides
    // between rejecting only this paste and failing the login.
    if !mode_code && let (Some(pending), Some(pasted)) = (poe_pending.clone(), code.clone()) {
        let parsed = opencode_api_types::js::parse_url(pasted.trim());
        let params: std::collections::HashMap<String, String> = match &parsed {
            Ok(url) => url.query_pairs().map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
            Err(_) => return Err("Paste the full URL from the browser's address bar".to_owned()),
        };
        if params.get("state").map(String::as_str) != Some(pending.state.as_str()) {
            return Err("This URL belongs to a different sign-in".to_owned());
        }
        if !matches!(pending.kind, PkceKind::Poe) {
            // Generic `OauthRedirect.submit`: a provider error in a
            // valid redirect fails the login with its detail; a
            // missing code rejects only this paste.
            if let Some(detail) = params
                .get("error_description")
                .or_else(|| params.get("error"))
                .filter(|value| !value.is_empty())
                .cloned()
                .or_else(|| params.get("error").cloned())
            {
                if let Some(sender) = pending.sender.lock().await.take() {
                    let _ = sender.send(Err(detail));
                }
                return Ok(());
            }
            if !params.contains_key("code") {
                return Err("The URL does not contain an authorization code".to_owned());
            }
        } else if let Some(message) = poe_callback_error(&params, &pending.state) {
            // A provider error in a valid redirect ends the sign-in;
            // a missing code is a paste-only rejection (TS `pasted`
            // fails before checkError in that case).
            if params.contains_key("error") {
                if let Some(sender) = pending.sender.lock().await.take() {
                    let _ = sender.send(Err(message));
                }
                return Ok(());
            }
            return Err("The URL does not contain an authorization code".to_owned());
        }
        let code = params.get("code").cloned().unwrap_or_default();
        if let Some(sender) = pending.sender.lock().await.take() {
            let _ = sender.send(Ok(code));
        }
        return Ok(());
    }
    // Auto attempt with a pasted redirect: TS forwards it to `submit`
    // and keeps polling the callback (which settles in background).
    if !mode_code
        && has_submit
        && let (Some(key), Some(code)) = (plugin_key.clone(), code.clone())
    {
        let Some(owner) = plugin_owner.clone() else {
            return Err("Integration.AttemptNotFound".to_owned());
        };
        return match owner.call_integration_submit(&key, &code).await {
            Ok(_) => Ok(()),
            Err(message) => Err(message),
        };
    }
    if mode_code && code.is_none() {
        return Err("integration_code_required: Authorization code is required".to_owned());
    }
    if completing {
        return Err(format!("OAuth attempt already completing: {attempt_id}"));
    }
    // Code-mode plugin attempt: invoke callback(code) in-session and settle.
    if let (Some(key), Some(code)) = (plugin_key, code.clone()) {
        let Some(owner) = plugin_owner else {
            return Err("Integration.AttemptNotFound".to_owned());
        };
        match owner.call_integration_code_callback(&key, &code).await {
            Ok(credential) => {
                settle_oauth_credential(attempt_id, id, &root, &label, &owner, &key, credential, store, bus).await;
                return Ok(());
            }
            Err(message) => {
                settle_oauth_failed(attempt_id, message.clone());
                return Err(message.clone());
            }
        }
    }
    Ok(())
}

async fn oauth_complete(
    id: &str,
    attempt_id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match read_connect_input(body).await? {
        Ok(input) => input,
        Err(reply) => return Ok(reply),
    };
    match located(query, directory, store, "integration oauth complete").await? {
        Ok((_, root)) => match oauth_complete_typed(id, attempt_id, input.code.clone(), &root, store, bus).await {
            Ok(()) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
            Err(message) if message == "Integration.AttemptNotFound" => attempt_not_found(id, attempt_id, "OAuth"),
            Err(message) if message.starts_with("Integration not found") => not_found(id),
            Err(message) if message.starts_with("integration_code_required:") => json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "Authorization code is required".into(),
                    kind: Some("integration_code_required".into()),
                    field: None,
                },
            ),
            Err(message) if message.starts_with("OAuth attempt already completing") => {
                super::unexpected("integration oauth complete", std::io::Error::other(message))
            }
            Err(message) => authorization_error(&message),
        },
        Err(reply) => Ok(reply),
    }
}

/// Typed oauth-cancel core shared by HTTP and the plugin host.
pub(super) fn oauth_cancel_typed(id: &str, attempt_id: &str) {
    let released = {
        let mut guard = oauth_attempts().lock().expect("oauth attempts poisoned");
        if let Some(attempt) = guard.get_mut(attempt_id)
            && attempt.integration_id == id
            && attempt.state == AttemptState::Pending
            && !attempt.settling
        {
            attempt.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            guard.remove(attempt_id).map(|attempt| (attempt.plugin_owner, attempt.plugin_key))
        } else {
            None
        }
    };
    if let Some((owner, key)) = released {
        release_oauth_authorization(owner, key);
    }
}

async fn oauth_cancel(
    id: &str,
    attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration oauth cancel").await? {
        Ok(_) => {
            oauth_cancel_typed(id, attempt_id);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// Typed `connect/command` core shared by HTTP and the plugin host:
/// spawns the method command and settles the attempt in the background.
/// Returns the new attempt id.
pub(super) async fn command_connect_typed(
    id: &str,
    root: &str,
    method_id: &str,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<String, String> {
    let Some(integration) = catalog_integration(id, root, store).await else {
        return Err(format!("Integration not found: {id}"));
    };
    let command = integration.methods.iter().find_map(|method| match method {
        IntegrationMethod::Command(command) if command.id.as_str() == method_id => Some(command.command.clone()),
        _ => None,
    });
    let Some(command) = command.filter(|command| !command.is_empty()) else {
        return Err(format!("Integration method not found: {id}/{method_id}"));
    };
    let _ = label.clone();
    command_connect_spawn(id, root, command, label, store, bus).await
}

async fn command_connect_spawn(
    id: &str,
    root: &str,
    command: Vec<String>,
    label: Option<String>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> Result<String, String> {
    let attempt_id = format!("con_{}", opencode_api::id::ascending());
    let created = now_ms();
    let expires = created + ATTEMPT_LIFETIME_MS;
    let child_holder: std::sync::Arc<std::sync::Mutex<Option<tokio::process::Child>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    {
        let mut guard = command_attempts().lock().expect("command attempts poisoned");
        guard.insert(
            attempt_id.clone(),
            CommandAttemptState {
                integration_id: id.to_owned(),
                label: label.clone(),
                state: AttemptState::Pending,
                message: String::new(),
                created,
                expires,
                remove_at: None,
                child: Some(child_holder.clone()),
            },
        );
    }
    let store_clone = store.clone();
    let bus_clone = bus.clone();
    let poll_attempt_id = attempt_id.clone();
    let poll_integration_id = id.to_owned();
    let poll_label = label.clone();
    let poll_root = root.to_owned();
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        let mut cmd = tokio::process::Command::new(&command[0]);
        cmd.args(&command[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                settle_command_failed(&poll_attempt_id, error.to_string());
                return;
            }
        };
        if let Some(mut stderr) = child.stderr.take() {
            let stderr_attempt = poll_attempt_id.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stderr.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                            let mut guard = command_attempts().lock().expect("command attempts poisoned");
                            if let Some(attempt) = guard.get_mut(&stderr_attempt)
                                && attempt.state == AttemptState::Pending
                            {
                                attempt.message.push_str(&text);
                            }
                        }
                    }
                }
            });
        }
        let stdout_buffer: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stdout_task = if let Some(mut stdout) = child.stdout.take() {
            let buffer = stdout_buffer.clone();
            Some(tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buffer.lock().expect("stdout buffer poisoned").extend_from_slice(&buf[..n]),
                    }
                }
            }))
        } else {
            None
        };
        {
            let mut slot = child_holder.lock().expect("child holder poisoned");
            *slot = Some(child);
        }
        // Poll try_wait (25ms) so cancel can take the child and kill it
        // (TS closes the attempt scope, terminating the process).
        let code = loop {
            let status = {
                let mut slot = child_holder.lock().expect("child holder poisoned");
                match slot.as_mut() {
                    Some(child) => child.try_wait().ok().flatten().map(|s| s.code()),
                    None => None,
                }
            };
            if let Some(code) = status {
                break code.unwrap_or(-1);
            }
            // Attempt cancelled/removed: the holder was drained by
            // command_cancel (which killed the child); stop here.
            let still_pending = {
                let guard = command_attempts().lock().expect("command attempts poisoned");
                guard.get(&poll_attempt_id).is_some_and(|a| a.state == AttemptState::Pending)
            };
            if !still_pending {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        };
        // The process exited; let the stdout drain finish before
        // reading the buffer (avoids settling on a partial read).
        if let Some(task) = stdout_task {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
        let output = stdout_buffer.lock().expect("stdout buffer poisoned").clone();
        if code != 0 {
            let message = {
                let guard = command_attempts().lock().expect("command attempts poisoned");
                guard.get(&poll_attempt_id).map(|a| a.message.trim().to_owned()).unwrap_or_default()
            };
            settle_command_failed(
                &poll_attempt_id,
                if message.is_empty() { format!("Authentication command exited {code}") } else { message },
            );
            return;
        }
        let credential = String::from_utf8_lossy(&output).trim().to_owned();
        if credential.is_empty() {
            settle_command_failed(&poll_attempt_id, "Authentication command returned no credential".into());
            return;
        }
        let claimed = {
            let mut guard = command_attempts().lock().expect("command attempts poisoned");
            match guard.get_mut(&poll_attempt_id) {
                Some(attempt) if attempt.state == AttemptState::Pending => {
                    attempt.state = AttemptState::Complete;
                    attempt.remove_at = Some(now_ms() + TERMINAL_RETENTION_MS);
                    true
                }
                _ => false,
            }
        };
        if claimed && let Some(info) = catalog_integration(&poll_integration_id, &poll_root, &store_clone).await {
            let value = serde_json::json!({ "type": "key", "key": credential });
            let _ = create_connection_credential(&bus_clone, &store_clone, &info, poll_label, value).await;
        }
    });
    Ok(attempt_id)
}

async fn command_connect(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match read_connect_input(body).await? {
        Ok(input) => input,
        Err(reply) => return Ok(reply),
    };
    match located(query, directory, store, "integration command connect").await? {
        Ok((location_ref, root)) => {
            let created_before = now_ms();
            match command_connect_typed(id, &root, input.method_id.as_deref().unwrap_or(""), input.label, store, bus)
                .await
            {
                Ok(attempt_id) => json(
                    StatusCode::OK,
                    opencode_api_types::IntegrationCommandConnectOutput {
                        location: location_ref,
                        data: opencode_api_types::IntegrationCommandAttempt {
                            attempt_id: attempt_id.into(),
                            time: attempt_time(created_before, created_before + ATTEMPT_LIFETIME_MS),
                        },
                    },
                ),
                Err(message) if message.starts_with("Integration not found") => not_found(id),
                Err(message) if message.starts_with("Integration method not found") => {
                    method_not_found(id, input.method_id.as_deref().unwrap_or(""))
                }
                Err(message) => Err(error::Error::msg(message)),
            }
        }
        Err(reply) => Ok(reply),
    }
}

fn settle_command_failed(attempt_id: &str, message: String) {
    let now = now_ms();
    let mut guard = command_attempts().lock().expect("command attempts poisoned");
    if let Some(attempt) = guard.get_mut(attempt_id)
        && attempt.state == AttemptState::Pending
    {
        attempt.state = AttemptState::Failed(message);
        attempt.remove_at = Some(now + TERMINAL_RETENTION_MS);
    }
}

/// Typed command-status core shared by HTTP and the plugin host.
pub(super) async fn command_status_typed(
    id: &str,
    attempt_id: &str,
    root: &str,
    store: &Store,
) -> Result<opencode_api_types::IntegrationCommandAttemptStatus, String> {
    if catalog_integration(id, root, store).await.is_none() {
        return Err(format!("Integration not found: {id}"));
    }
    scrub_command(now_ms());
    let guard = command_attempts().lock().expect("command attempts poisoned");
    let Some(attempt) = guard.get(attempt_id).filter(|item| item.integration_id == id) else {
        return Err("Integration.AttemptNotFound".to_owned());
    };
    let time = command_attempt_time(attempt.created, attempt.expires);
    Ok(match &attempt.state {
        AttemptState::Pending => {
            let mut pending = opencode_api_types::IntegrationCommandAttemptStatusPending {
                status: tag::Pending,
                time,
                message: None,
            };
            if !attempt.message.is_empty() {
                pending.message = Some(attempt.message.clone());
            }
            opencode_api_types::IntegrationCommandAttemptStatus::Pending(pending)
        }
        AttemptState::Complete => opencode_api_types::IntegrationCommandAttemptStatus::Complete(
            opencode_api_types::IntegrationCommandAttemptStatusComplete { status: tag::Complete, time },
        ),
        AttemptState::Failed(message) => opencode_api_types::IntegrationCommandAttemptStatus::Failed(
            opencode_api_types::IntegrationCommandAttemptStatusFailed {
                status: tag::Failed,
                message: if message.is_empty() { "Authentication failed".into() } else { message.clone() },
                time,
            },
        ),
        AttemptState::Expired => opencode_api_types::IntegrationCommandAttemptStatus::Expired(
            opencode_api_types::IntegrationCommandAttemptStatusExpired { status: tag::Expired, time },
        ),
    })
}

async fn command_status(
    id: &str,
    attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration command status").await? {
        Ok((location_ref, root)) => {
            if catalog_integration(id, &root, store).await.is_none() {
                return not_found(id);
            }
            scrub_command(now_ms());
            let guard = command_attempts().lock().expect("command attempts poisoned");
            let Some(attempt) = guard.get(attempt_id).filter(|item| item.integration_id == id) else {
                return attempt_not_found(id, attempt_id, "Command");
            };
            let time = command_attempt_time(attempt.created, attempt.expires);
            let status = match &attempt.state {
                AttemptState::Pending => {
                    let mut pending = opencode_api_types::IntegrationCommandAttemptStatusPending {
                        status: tag::Pending,
                        time,
                        message: None,
                    };
                    if !attempt.message.is_empty() {
                        pending.message = Some(attempt.message.clone());
                    }
                    opencode_api_types::IntegrationCommandAttemptStatus::Pending(pending)
                }
                AttemptState::Complete => opencode_api_types::IntegrationCommandAttemptStatus::Complete(
                    opencode_api_types::IntegrationCommandAttemptStatusComplete { status: tag::Complete, time },
                ),
                AttemptState::Failed(message) => opencode_api_types::IntegrationCommandAttemptStatus::Failed(
                    opencode_api_types::IntegrationCommandAttemptStatusFailed {
                        status: tag::Failed,
                        message: if message.is_empty() { "Authentication failed".into() } else { message.clone() },
                        time,
                    },
                ),
                AttemptState::Expired => opencode_api_types::IntegrationCommandAttemptStatus::Expired(
                    opencode_api_types::IntegrationCommandAttemptStatusExpired { status: tag::Expired, time },
                ),
            };
            json(
                StatusCode::OK,
                opencode_api_types::IntegrationCommandStatusOutput { location: location_ref, data: status },
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// Typed command-cancel core shared by HTTP and the plugin host.
pub(super) fn command_cancel_typed(id: &str, attempt_id: &str) {
    let mut guard = command_attempts().lock().expect("command attempts poisoned");
    if let Some(attempt) = guard.get_mut(attempt_id)
        && attempt.integration_id == id
        && attempt.state == AttemptState::Pending
    {
        if let Some(holder) = &attempt.child
            && let Ok(mut slot) = holder.lock()
            && let Some(child) = slot.as_mut()
        {
            let _ = child.start_kill();
        }
        guard.remove(attempt_id);
    }
}

async fn command_cancel(
    id: &str,
    attempt_id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store, "integration command cancel").await? {
        Ok(_) => {
            command_cancel_typed(id, attempt_id);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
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
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    use hyper::Method;
    let query_owned = query.map(ToOwned::to_owned);
    let directory_owned = directory.map(ToOwned::to_owned);
    let query_ref = query_owned.as_deref();
    let directory_ref = directory_owned.as_deref();
    match (method, suffix) {
        (&Method::POST, "connect/key") => {
            connect_key(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store, bus).await
        }
        (&Method::POST, "connect/external") => {
            connect_external(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store, bus).await
        }
        (&Method::POST, "connect/oauth") => {
            oauth_connect(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store, bus).await
        }
        (&Method::GET, rest) if rest.starts_with("connect/oauth/") => {
            let attempt = &rest["connect/oauth/".len()..];
            oauth_status(id, attempt, query_ref, directory_ref, store).await
        }
        (&Method::POST, rest) if rest.starts_with("connect/oauth/") && rest.ends_with("/complete") => {
            let attempt = &rest["connect/oauth/".len()..rest.len() - "/complete".len()];
            oauth_complete(id, attempt, body.unwrap_or_else(empty_body), query_ref, directory_ref, store, bus).await
        }
        (&Method::DELETE, rest) if rest.starts_with("connect/oauth/") => {
            oauth_cancel(id, &rest["connect/oauth/".len()..], query_ref, directory_ref, store).await
        }
        (&Method::POST, "connect/command") => {
            command_connect(id, body.unwrap_or_else(empty_body), query_ref, directory_ref, store, bus).await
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

#[cfg(test)]
mod chatgpt_jwks_tests {
    use super::*;

    // RS256 vector generated with openssl from a 2048-bit key:
    // signing input, signature, and the public JWK (n/e, kid "k1").
    const HEADER: &str = "eyJhbGciOiAiUlMyNTYiLCAidHlwIjogIkpXVCIsICJraWQiOiAiazEifQ";
    const CLAIMS: &str = "eyJpc3MiOiAiaHR0cHM6Ly9hdXRoLm9wZW5haS5jb20iLCAiYXVkIjogImNnLWNsaWVudC0xIiwgImV4cCI6IDk5OTk5OTk5OTksICJzdWIiOiAidTEiLCAibm9uY2UiOiAibjEiLCAiZW1haWwiOiAibWFyaWFAYWNtZS5kZXYifQ";
    const SIGNATURE: &str = "a3Xdp3-AeD6nGAw-827bbUAMPHUrWTtCsKSJZEYOU4bTQynR_iyauAw5ugl12DQEDbC9ySqCzvCiVi1DVgjwrbDrU5V3GiF5bxiRMldC4uDdx6OWuxuElu_CCzO9--jQnO5WmoxPJmEerqxnDBC_DukX6kR7bHIEmp0LxskcJOx6Ue9aMZcq6hPLfjqW7UlVq5USDX_oD9MqKCyWx1VNkc88N1I99wzEQ-lPbwPn_xtgvD2NTeX-CdG1IAc7ipr6hiidb6CQtYH_CHGYidCLmy4gym2RkGcVuZVXnsZEyN9ljte2_36Vz2FNSs_lbZy9W1LpDSyv5fIk4rzBYTGscA";
    const N_B64: &str = "8o2mOzeO7UyidmyfvX33fgeyshSaijdAU7QjCt7rJneyNt_wBcXCoVlhGKQ8c6wkMVkEAeO2OCuBDcJhWPpKD2ZZIq6bv_VAqC30R9_jUfoRyh19QS9coSPoO3l5Ix6DmtY6BwKIgfXnyhIxYbAKssebnrf7_0Hx9yIq0peBGAl4eE0TxkVoEnQ5QXPReQXyFqssAEzzICmSXomm4TeVMsS4946QqhCyqUatofh3b_hSPIq0xBBtG17KlRXrfNzE3afpjnZbeNAbGmvESSRGpDsTC8nBpzy2brvkseLZgholuh3UO9fWy_XW9Fxwz8GD-lX73-nXHqPk97B7mEQy9w";

    #[test]
    fn jwks_rsapublic_verifies_rs256() {
        let jwks = serde_json::json!({"keys": [{
            "kty": "RSA", "kid": "k1", "n": N_B64, "e": "AQAB",
        }]});
        let rsapublic = chatgpt_jwks_key(&jwks, "k1").expect("spki");
        let signature = gunb64(SIGNATURE).expect("signature bytes");
        let signing = format!("{HEADER}.{CLAIMS}");
        ring::signature::UnparsedPublicKey::new(&ring::signature::RSA_PKCS1_2048_8192_SHA256, &rsapublic)
            .verify(signing.as_bytes(), &signature)
            .expect("openssl signature verifies against the JWK RSAPublicKey");
    }
}

#[cfg(test)]
mod google_dpop_tests {
    use super::*;

    #[test]
    fn generated_key_signs_a_verifiable_proof() {
        let key = google_dpop_keygen().expect("keygen");
        let proof =
            google_dpop_proof(&key, GOOGLE_AI_PLAN_TOKEN_URL, "jti-1", 1_700_000_000, Some("n-1")).expect("proof");
        let mut parts = proof.split('.');
        let header_b64 = parts.next().expect("header");
        let claims_b64 = parts.next().expect("claims");
        let signature_b64 = parts.next().expect("signature");
        let header: serde_json::Value =
            serde_json::from_slice(&gunb64(header_b64).expect("header bytes")).expect("header json");
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["jwk"]["kty"], "EC");
        assert_eq!(header["jwk"]["crv"], "P-256");
        assert_eq!(header["jwk"]["x"], key.x);
        assert_eq!(header["jwk"]["y"], key.y);
        assert!(header["jwk"].get("d").is_none());
        let claims: serde_json::Value =
            serde_json::from_slice(&gunb64(claims_b64).expect("claims bytes")).expect("claims json");
        assert_eq!(claims["jti"], "jti-1");
        assert_eq!(claims["htm"], "POST");
        assert_eq!(claims["htu"], GOOGLE_AI_PLAN_TOKEN_URL);
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["nonce"], "n-1");
        let signature = gunb64(signature_b64).expect("signature bytes");
        assert_eq!(signature.len(), 64);
        let signing_input = format!("{header_b64}.{claims_b64}");
        let mut public = vec![4u8];
        public.extend_from_slice(&gunb64(&key.x).expect("x"));
        public.extend_from_slice(&gunb64(&key.y).expect("y"));
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, public.as_slice())
            .verify(signing_input.as_bytes(), &signature)
            .expect("proof verifies against the generated public key");
    }
}
