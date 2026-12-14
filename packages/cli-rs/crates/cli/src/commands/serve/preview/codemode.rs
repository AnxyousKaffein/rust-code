//! Session Code Mode (`execute` tool + catalog slices, TS `CodeModeTool`
//! subset): available only with `full_codemode` on and `execute` not denied.
//! The catalog is built purely from the tools this drain actually registers
//! (builtins as unlisted standalone lines under the TS budget, MCP servers
//! as namespaces) — never invented. Scripts run fresh per call in the
//! embedded psychoscript VM with `tools`/`search` hosts; results settle as
//! TS `{output, toolCalls, files}` (files collected from tool file parts).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use psychoscript::{Call, HostFunction, HostString, HostValue, Limits, ProgramOptions, Runtime};
use serde_json::Value;

use super::automation_code::{host_from_json_pub, json_from_host_pub};

/// TS `searchSignature` literal (host-owned instruction text).
pub(super) const SEARCH_SIGNATURE: &str = "search(query: string | { namespace?: string, query?: string, limit?: number, offset?: number }): { items: Array<{ path: string, description: string, signature: string }>, remaining: number, next: { offset: number } | null }";

/// TS catalog header (verbatim).
pub(super) const CATALOG_HEADER: &str = "# Code Mode\n\nThe tools and namespaces below, and `search`, cannot be called directly: they only work as JavaScript inside `execute`. Every other tool you have is a normal tool call: call it directly, never inside `execute`.\n\nTools with signatures below are ready to call on `tools` with `await`. For any other tool (standalone tools without signatures, or tools in a namespace) call `search(...)` first and use the exact `path` and `signature` it returns, for example `await tools.github.get_issue({ ... })`. Search before saying you can't do something. Never guess names or arguments.\n\n- ";
const CATALOG_BUDGET: usize = 2000;

fn identifier_segment(segment: &str) -> bool {
    let mut chars = segment.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    segment.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// TS `toolExpression`.
pub(super) fn tool_expression(path: &str) -> String {
    let mut out = String::from("tools");
    for segment in path.split('.') {
        if identifier_segment(segment) {
            out.push('.');
            out.push_str(segment);
        } else {
            out.push_str(&format!("[{}]", serde_json::to_string(segment).unwrap_or_default()));
        }
    }
    out
}

fn first_sentence(description: &str) -> String {
    let first = description.trim().lines().next().unwrap_or("").trim();
    let mut end = first.len();
    for (index, ch) in first.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            let next = first[index + ch.len_utf8()..].chars().next();
            if next.is_none() || next.is_some_and(|c| c.is_whitespace()) {
                end = index + ch.len_utf8();
                break;
            }
        }
    }
    first[..end].trim().to_owned()
}

/// One catalog entry (standalone tool or namespaced tool).
#[derive(Clone)]
pub(super) struct CatalogEntry {
    pub path: String,
    pub name: String,
    pub description: String,
    pub signature: String,
}

/// Builds the rendered catalog text + search entries from the drain's real
/// tools: builtins/MCP-direct as unlisted standalone lines (TS budget),
/// MCP servers as namespaces with their tools searchable.
pub(super) fn build_catalog(
    standalone: &[(String, String, String)], // (path, name, description)
    namespaces: &BTreeMap<String, Vec<(String, String, String)>>, // server -> (tool, description, signature)
) -> (String, Vec<CatalogEntry>) {
    let mut entries: Vec<CatalogEntry> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();

    // Standalone unlisted tools in registration order under the budget.
    let mut shown: Vec<(String, String)> = Vec::new();
    let mut total = 0usize;
    for (path, _name, description) in standalone {
        let sentence = first_sentence(description);
        let text = if sentence.is_empty() {
            format!("- {}", tool_expression(path))
        } else {
            format!("- {} // {}", tool_expression(path), sentence)
        };
        total += super::context_usage::estimate_tokens(text.len(), 4.0).max(0) as usize;
        if total > CATALOG_BUDGET {
            break;
        }
        shown.push((path.clone(), text));
    }
    if !shown.is_empty() {
        blocks.push("Other tools (look up the signature with `search(...)` before calling):".into());
        let mut sorted = shown.clone();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, text) in &sorted {
            blocks.push(text.clone());
            entries.push(CatalogEntry {
                path: path.clone(),
                name: path.clone(),
                description: standalone
                    .iter()
                    .find(|(p, _, _)| p == path)
                    .map(|(_, _, d)| d.clone())
                    .unwrap_or_default(),
                signature: String::new(),
            });
        }
        if shown.len() < standalone.len() {
            blocks.push("More tools aren't listed here: find them with `search(...)`.".into());
        }
    }

    for (server, tools) in namespaces {
        if tools.is_empty() {
            continue;
        }
        blocks.push(format!("- {server}"));
        for (tool, description, signature) in tools {
            let path = format!("{server}.{tool}");
            let first = description.lines().next().unwrap_or("").trim_end();
            blocks.push(format!("  - {tool}{}", if first.is_empty() { String::new() } else { format!(" // {first}") }));
            entries.push(CatalogEntry {
                path,
                name: tool.clone(),
                description: description.clone(),
                signature: signature.clone(),
            });
        }
    }

    let text = if blocks.is_empty() {
        "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.".to_owned()
    } else {
        format!("{CATALOG_HEADER}{SEARCH_SIGNATURE}\n\n## Tools\n\n{}\n\n## Namespaces\n\nA namespace is not a tool. Call `search({{ namespace }})` to find its tools.\n\n{}", blocks.join("\n"), "")
            .trim_end()
            .to_owned()
    };
    (text, entries)
}

/// One executed inner call row (TS `ExecuteCall` minus metadata for output).
#[derive(Clone)]
pub(super) struct CallRow {
    pub(super) tool: String,
    pub(super) status: String,
    pub(super) input: Option<Value>,
}

pub(super) struct Recorder {
    pub(super) rows: Mutex<Vec<CallRow>>,
    pub(super) files: Mutex<Vec<Value>>,
}

impl Recorder {
    pub(super) fn new() -> Self {
        Self { rows: Mutex::new(Vec::new()), files: Mutex::new(Vec::new()) }
    }
    pub(super) fn start(&self, tool: &str, input: &Value) -> usize {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        rows.push(CallRow {
            tool: tool.to_owned(),
            status: "running".into(),
            input: if input.as_object().is_some_and(|map| !map.is_empty()) { Some(input.clone()) } else { None },
        });
        rows.len() - 1
    }
    pub(super) fn settle(&self, index: usize, ok: bool) {
        let mut rows = self.rows.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(row) = rows.get_mut(index) {
            row.status = if ok { "completed" } else { "error" }.into();
        }
    }
}

/// Minimal real `Bun` global for full Code Mode (TS `CodeModeBun` subset):
/// `new Bun.Glob(pattern)` with `scanSync` confined to the session root,
/// reusing the preview glob matcher.
fn bun_glob_global(root: &str) -> HostValue {
    let root = root.to_owned();
    let glob_ctor = {
        let root = root.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &Call| -> HostValue {
            let pattern = args
                .first()
                .and_then(json_from_host_pub)
                .and_then(|value| value.as_str().map(ToOwned::to_owned))
                .unwrap_or_default();
            let root = root.clone();
            let scan_root = root.clone();
            let scan_pattern = pattern.clone();
            let sync_root = root.clone();
            let sync_pattern = pattern.clone();
            let scan_sync = HostFunction::new(move |_scan_args: Vec<HostValue>, _call: &Call| -> HostValue {
                let canonical_root =
                    std::fs::canonicalize(&sync_root).unwrap_or_else(|_| std::path::PathBuf::from(&sync_root));
                let mut found: Vec<String> = Vec::new();
                super::runner::collect_glob_matches_pub(
                    &canonical_root,
                    &canonical_root,
                    &sync_pattern,
                    false,
                    &mut found,
                );
                found.sort();
                host_from_json_pub(&serde_json::Value::Array(
                    found.into_iter().map(serde_json::Value::String).collect(),
                ))
            });
            let scan_async = HostFunction::new_async(move |_scan_args: Vec<HostValue>, _call: Call| {
                let scan_root = scan_root.clone();
                let scan_pattern = scan_pattern.clone();
                async move {
                    let canonical_root =
                        std::fs::canonicalize(&scan_root).unwrap_or_else(|_| std::path::PathBuf::from(&scan_root));
                    let mut found: Vec<String> = Vec::new();
                    super::runner::collect_glob_matches_pub(
                        &canonical_root,
                        &canonical_root,
                        &scan_pattern,
                        false,
                        &mut found,
                    );
                    found.sort();
                    Ok::<HostValue, HostValue>(host_from_json_pub(&serde_json::Value::Array(
                        found.into_iter().map(serde_json::Value::String).collect(),
                    )))
                }
            });
            let match_pattern = pattern.clone();
            let match_fn = HostFunction::new(move |match_args: Vec<HostValue>, _call: &Call| -> HostValue {
                let target = match_args
                    .first()
                    .and_then(json_from_host_pub)
                    .and_then(|value| value.as_str().map(ToOwned::to_owned))
                    .unwrap_or_default();
                HostValue::Bool(super::runner::glob_match_pub(&match_pattern, &target))
            });
            HostValue::Object(vec![
                (HostString::from("pattern"), HostValue::String(HostString::from(pattern.as_str()))),
                (HostString::from("scanSync"), HostValue::Function(scan_sync)),
                (HostString::from("scan"), HostValue::Function(scan_async)),
                (HostString::from("match"), HostValue::Function(match_fn)),
            ])
        })
    };
    HostValue::Object(vec![(HostString::from("Glob"), HostValue::Function(glob_ctor.constructible()))])
}

/// Runs one `execute` program over the drain's tools. `recorder` is shared
/// with the host closures the caller built (they row-start/settle there).
/// Never panics on script errors: they settle as `{output, error:true}`.
pub(super) async fn run_execute(
    code: &str,
    entries: &[CatalogEntry],
    standalone_hosts: Vec<(String, HostValue)>,
    namespace_hosts: Vec<(String, Vec<(String, HostValue)>)>,
    recorder: &Arc<Recorder>,
    root: Option<&str>,
) -> Value {
    let mut fields: Vec<(HostString, HostValue)> = Vec::new();
    for (name, host) in standalone_hosts {
        fields.push((HostString::from(name.as_str()), host));
    }
    for (server, tools) in &namespace_hosts {
        fields.push((
            HostString::from(server.as_str()),
            HostValue::Object(tools.iter().map(|(n, h)| (HostString::from(n.as_str()), h.clone())).collect()),
        ));
    }
    let tools_value = HostValue::Object(fields);

    // `search` host: exact path/expression first, then word-ranked matches.
    let search_entries = Arc::new(entries.to_vec());
    let search_host = {
        let entries = search_entries.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &Call| -> HostValue {
            let input = args.first().and_then(json_from_host_pub).unwrap_or(Value::Object(Default::default()));
            let query_text = input.get("query").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let namespace = input.get("namespace").and_then(Value::as_str).map(ToOwned::to_owned);
            let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let scoped: Vec<&CatalogEntry> = entries
                .iter()
                .filter(|entry| match &namespace {
                    None => true,
                    Some(ns) => entry.path == *ns || entry.path.starts_with(&format!("{ns}.")),
                })
                .collect();
            let by_path = query_text.trim_start_matches("tools.");
            let exact = scoped
                .iter()
                .find(|entry| entry.path == by_path || tool_expression(&entry.path) == query_text)
                .cloned();
            let ranked: Vec<&CatalogEntry> = match exact {
                Some(entry) => vec![entry],
                None => {
                    let words: Vec<String> = query_text
                        .to_lowercase()
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|w| !w.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                    let mut scored: Vec<(usize, &CatalogEntry)> = scoped
                        .iter()
                        .map(|entry| {
                            let hay = format!(
                                "{} {} {}",
                                entry.path.to_lowercase(),
                                entry.name.to_lowercase(),
                                entry.description.to_lowercase()
                            );
                            let score = words.iter().filter(|word| hay.contains(word.as_str())).count();
                            (score, *entry)
                        })
                        .filter(|(score, _)| *score > 0)
                        .collect();
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
                    scored.into_iter().map(|(_, entry)| entry).collect()
                }
            };
            let total = ranked.len();
            let items: Vec<Value> = ranked
                .iter()
                .skip(offset)
                .take(limit)
                .map(|entry| {
                    serde_json::json!({
                        "path": tool_expression(&entry.path),
                        "description": entry.description,
                        "signature": entry.signature,
                    })
                })
                .collect();
            let remaining = total.saturating_sub(offset + items.len());
            let next = if remaining > 0 { serde_json::json!({ "offset": offset + items.len() }) } else { Value::Null };
            host_from_json_pub(&serde_json::json!({ "items": items, "remaining": remaining, "next": next }))
        })
    };

    let bun_global = root.map(bun_glob_global);
    let runtime = Runtime::make()
        .offload(false)
        .limits(Limits { max_source_bytes: Some(1 << 20), ..Limits::default() })
        .globals(move |_run| {
            let mut globals = vec![
                ("tools".to_owned(), tools_value.clone()),
                ("search".to_owned(), HostValue::Function(search_host.clone())),
            ];
            if let Some(bun) = &bun_global {
                globals.push(("Bun".to_owned(), bun.clone()));
            }
            globals
        });
    let compiled = match runtime.compile(code) {
        Ok(compiled) => compiled,
        Err(diag) => {
            return serde_json::json!({
                "output": diag.message_lossy(),
                "toolCalls": [],
                "files": [],
                "error": true,
            });
        }
    };
    let program = runtime.program(&compiled, &ProgramOptions::new());
    let outcome = match program.run_async().await {
        Ok(outcome) => outcome,
        Err(_) => {
            return serde_json::json!({
                "output": "interrupted",
                "toolCalls": [],
                "files": [],
                "error": true,
            });
        }
    };
    let rows = recorder.rows.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let tool_calls: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut call = serde_json::json!({ "tool": row.tool, "status": row.status });
            if let Some(input) = &row.input {
                call["input"] = input.clone();
            }
            call
        })
        .collect();
    let files = recorder.files.lock().unwrap_or_else(|p| p.into_inner()).clone();
    match outcome.json() {
        Ok(value) => {
            let logs = outcome.log_lines();
            let mut parts: Vec<String> = Vec::new();
            if !value.is_null() {
                parts.push(match &value {
                    Value::String(text) => text.clone(),
                    _ => serde_json::to_string(&value).unwrap_or_default(),
                });
            }
            if !logs.is_empty() {
                parts.push(format!("Logs:\n{}", logs.join("\n")));
            }
            serde_json::json!({
                "output": parts.join("\n\n"),
                "toolCalls": tool_calls,
                "files": files,
            })
        }
        Err(diag) => serde_json::json!({
            "output": diag.message_lossy(),
            "toolCalls": tool_calls,
            "files": files,
            "error": true,
        }),
    }
}
