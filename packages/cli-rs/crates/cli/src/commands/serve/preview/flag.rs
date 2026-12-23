//! Location-scoped feature flags for the preview (TS `Flag.resolve` subset):
//! `OPENCODE_FLAGS` overrides, then `experimental.<key>` / `all_flags` from the
//! latest config document, then on for this local build (opt-in-only flags skip
//! wildcards). Used by routes that gate on a flag (today: MCP Apps).

use opencode_api_types::ConfigEntry;

/// Whether `key` is enabled for `root` (no store needed: entries load from disk).
pub(super) async fn enabled(root: &str, key: &str) -> bool {
    let overrides = std::env::var("OPENCODE_FLAGS").unwrap_or_default();
    let mut all = false;
    let mut explicit: Option<bool> = None;
    for part in overrides.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(name) = part.strip_prefix('-') {
            if name == "all" {
                all = false;
            } else if name == key {
                explicit = Some(false);
            }
        } else if part == "all" {
            all = true;
        } else if part == key {
            explicit = Some(true);
        }
    }
    if let Some(value) = explicit {
        return value;
    }
    let opt_in_only = matches!(key, "todo" | "env_secrets" | "model_speeds");
    if all && !opt_in_only {
        return true;
    }
    let entries = super::startup::entries_for(root).await.unwrap_or_default();
    if let Some(value) = experimental_value(&entries, key) {
        return value;
    }
    if !opt_in_only {
        if let Some(all_flags) = latest_bool(&entries, |info| info.experimental.as_ref().and_then(|e| e.all_flags)) {
            return all_flags;
        }
        return true;
    }
    false
}

/// Resolve `key` from already-loaded entries (TS `Flag.resolve`):
/// env overrides, then `experimental.<key>` / `all_flags` from the
/// highest-priority document, then on for this local build.
pub(super) fn enabled_from_entries(entries: &[ConfigEntry], key: &str) -> bool {
    let overrides = std::env::var("OPENCODE_FLAGS").unwrap_or_default();
    let mut all = false;
    let mut explicit: Option<bool> = None;
    for part in overrides.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(name) = part.strip_prefix('-') {
            if name == "all" {
                all = false;
            } else if name == key {
                explicit = Some(false);
            }
        } else if part == "all" {
            all = true;
        } else if part == key {
            explicit = Some(true);
        }
    }
    if let Some(value) = explicit {
        return value;
    }
    let opt_in_only = matches!(key, "todo" | "env_secrets" | "model_speeds");
    if all && !opt_in_only {
        return true;
    }
    if let Some(value) = experimental_value(entries, key) {
        return value;
    }
    if !opt_in_only {
        if let Some(all_flags) = latest_bool(entries, |info| info.experimental.as_ref().and_then(|e| e.all_flags)) {
            return all_flags;
        }
        return true;
    }
    false
}

fn experimental_value(entries: &[ConfigEntry], key: &str) -> Option<bool> {
    for entry in entries.iter().rev() {
        let ConfigEntry::Document(document) = entry else { continue };
        let Some(experimental) = &document.info.experimental else { continue };
        return match key {
            "mcp_apps" => experimental.mcp_apps,
            "full_codemode" => experimental.full_codemode,
            "codemode_agents" => experimental.codemode_agents,
            "machines" => experimental.machines,
            "project_overlay" => experimental.project_overlay,
            _ => None,
        };
    }
    None
}

fn latest_bool(
    entries: &[ConfigEntry],
    pick: impl Fn(&opencode_api_types::ConfigEntryDocumentInfo) -> Option<bool>,
) -> Option<bool> {
    entries.iter().rev().find_map(|entry| match entry {
        ConfigEntry::Document(document) => pick(&document.info),
        _ => None,
    })
}

/// Whether MCP Apps are enabled for `root` (TS `Flag.enabled("mcp_apps")`).
pub(super) async fn mcp_apps_enabled(root: &str) -> bool {
    enabled(root, "mcp_apps").await
}

/// Whether full Code Mode is enabled for `root` (TS `Flag.enabled("full_codemode")`).
pub(super) async fn full_codemode_enabled(root: &str) -> bool {
    enabled(root, "full_codemode").await
}

/// Whether Code Mode agents are enabled for `root` (TS `Flag.enabled("codemode_agents")`).
pub(super) async fn codemode_agents_enabled(root: &str) -> bool {
    enabled(root, "codemode_agents").await
}
