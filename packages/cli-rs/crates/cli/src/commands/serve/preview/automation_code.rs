//! Code Mode automation runtime (TS `AutomationCode.run` subset): executes a
//! program in the embedded psychoscript VM with `input = {state, now, runs,
//! args}` bindings and a `tools` host surface backed by the preview's own
//! tools (builtins + connected MCP servers). The scan is textual
//! (`tools.<path>` references, TS `scanProgram` subset): forbidden automation
//! tools and unknown paths fail the way TS's scan/resolution do. The result
//! must be nothing or `{state?, done?, send?}` (TS `decodeCodeResult`).

use psychoscript::{Call, Data, HostFunction, HostString, HostValue, Limits, ProgramOptions, Runtime};
use serde_json::Value;

/// Tools an automation program may never call unattended (TS `FORBIDDEN_TOOLS`).
const FORBIDDEN_TOOLS: &[&str] = &[
    "automation.create",
    "automation.update",
    "automation.pause",
    "automation.resume",
    "automation.delete",
    "opencode.session.move",
];

/// Builtin preview tools callable from automation code.
const BUILTIN_TOOLS: &[&str] = &["read", "shell", "write", "edit", "glob", "grep", "patch", "skill"];

/// Scan a program for `tools.<path>` / `tools["a"]["b"]` references, in
/// first-use order.
pub(super) fn scan_tools(code: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = code.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if code[i..].starts_with("tools.") {
            let rest = &code[i + 6..];
            let mut path = String::new();
            for ch in rest.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-' {
                    path.push(ch);
                } else {
                    break;
                }
            }
            let path = path.trim_end_matches('.');
            if !path.is_empty() && !out.contains(&path.to_owned()) {
                out.push(path.to_owned());
            }
            i += 6 + path.len();
            continue;
        }
        if code[i..].starts_with("tools[") {
            let mut j = i + 6;
            let mut segments: Vec<String> = Vec::new();
            while j < bytes.len() {
                match bytes[j] {
                    b'"' | b'\'' => {
                        let quote = bytes[j] as char;
                        let start = j + 1;
                        let mut end = start;
                        while end < bytes.len() && bytes[end] as char != quote {
                            end += 1;
                        }
                        segments.push(code[start..end].to_owned());
                        j = end + 1;
                    }
                    b']' => {
                        j += 1;
                        if j < bytes.len() && bytes[j] == b'[' {
                            continue;
                        }
                        break;
                    }
                    _ => break,
                }
            }
            if !segments.is_empty() {
                let path = segments.join(".");
                if !out.contains(&path) {
                    out.push(path);
                }
            }
            i = j.max(i + 6);
            continue;
        }
        i += 1;
    }
    out
}

/// Host value from a JSON value.
pub(super) fn host_from_json_pub(value: &Value) -> HostValue {
    host_from_json(value)
}

fn host_from_json(value: &Value) -> HostValue {
    match value {
        Value::Null => HostValue::Null,
        Value::Bool(b) => HostValue::Bool(*b),
        Value::Number(n) => n.as_f64().map_or(HostValue::Null, HostValue::Number),
        Value::String(s) => HostValue::String(HostString::from(s.as_str())),
        Value::Array(items) => HostValue::Array(items.iter().map(host_from_json).map(Some).collect()),
        Value::Object(map) => {
            HostValue::Object(map.iter().map(|(k, v)| (HostString::from(k.as_str()), host_from_json(v))).collect())
        }
    }
}

/// JSON value from a host value (`None` for functions/undefined-ish values:
/// objects drop such fields, arrays null them, top-level becomes null).
pub(super) fn json_from_host_pub(value: &HostValue) -> Option<Value> {
    json_from_host(value)
}

fn json_from_host(value: &HostValue) -> Option<Value> {
    match value {
        HostValue::Undefined | HostValue::Function(_) => None,
        HostValue::Null => Some(Value::Null),
        HostValue::Bool(b) => Some(Value::Bool(*b)),
        HostValue::Number(n) => serde_json::Number::from_f64(*n).map(Value::Number),
        HostValue::String(s) => Some(Value::String(s.to_string_lossy().into_owned())),
        HostValue::Array(items) => Some(Value::Array(
            items.iter().map(|item| item.as_ref().and_then(json_from_host).unwrap_or(Value::Null)).collect(),
        )),
        HostValue::Object(fields) => {
            let mut map = serde_json::Map::new();
            for (key, field) in fields {
                if let Some(converted) = json_from_host(field) {
                    map.insert(key.to_string_lossy().into_owned(), converted);
                }
            }
            Some(Value::Object(map))
        }
        HostValue::Bytes(bytes) | HostValue::Buffer(bytes) => {
            Some(Value::String(base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)))
        }
        _ => None,
    }
}

/// One resolved tool the program may call.
pub(super) struct ResolvedTool {
    qualified: String,
    target: ToolTarget,
}

#[derive(Clone)]
enum ToolTarget {
    Builtin(String),
    Mcp { server: String, tool: String },
}

/// Resolve scanned paths against builtins and connected MCP servers.
/// Errors mirror TS: forbidden tool message, else unknown tool.
pub(super) fn resolve_tools(scanned: &[String]) -> Result<Vec<ResolvedTool>, String> {
    let mut connected: Vec<(String, String, String)> = Vec::new();
    if let Some(tools) = super::mcp::servers_try_lock() {
        for (_effective, server, tool_name, _desc, _schema) in tools {
            connected.push((format!("{server}.{tool_name}"), server.clone(), tool_name.clone()));
            connected.push((format!("{server}_{tool_name}"), server, tool_name));
        }
    }
    let mut out = Vec::new();
    for path in scanned {
        if FORBIDDEN_TOOLS.contains(&path.as_str()) {
            return Err(format!("Tool {path} cannot be used inside an automation"));
        }
        if BUILTIN_TOOLS.contains(&path.as_str()) {
            out.push(ResolvedTool { qualified: path.clone(), target: ToolTarget::Builtin(path.clone()) });
            continue;
        }
        if let Some((_, server, tool)) = connected.iter().find(|(qualified, _, _)| qualified == path) {
            out.push(ResolvedTool {
                qualified: path.clone(),
                target: ToolTarget::Mcp { server: server.clone(), tool: tool.clone() },
            });
            continue;
        }
        return Err(format!("Unknown Code Mode tool: {path}"));
    }
    Ok(out)
}

/// Decoded program result (TS `Automation.decodeCodeResult`).
#[derive(Debug, Default)]
pub(super) struct CodeOutcome {
    pub state: Option<Value>,
    pub done: bool,
    pub send: Option<Value>,
    /// Bounded program logs (TS `outcome.output`).
    pub output: Option<String>,
}

fn decode_outcome(value: &Value) -> Result<CodeOutcome, String> {
    if value.is_null() {
        return Ok(CodeOutcome::default());
    }
    let Some(object) = value.as_object() else {
        return Err("the result is not an object".into());
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "state" | "done" | "send") {
            return Err(format!("unknown key {key:?}"));
        }
    }
    let done = match object.get("done") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err("done must be a boolean".into()),
    };
    Ok(CodeOutcome { state: object.get("state").cloned(), done, send: object.get("send").cloned(), output: None })
}

fn host_error(message: &str) -> HostValue {
    HostValue::Error(Box::new(psychoscript::HostError::new(message.to_owned())))
}

/// One async host function executing a tool.
fn tool_host(tool: &ResolvedTool, root: &str, ruleset: &opencode_api_types::PermissionRuleset) -> HostValue {
    let target = tool.target.clone();
    let root = root.to_owned();
    let ruleset = ruleset.clone();
    HostFunction::new_async(move |args: Vec<HostValue>, _call: Call| {
        let target = target.clone();
        let root = root.clone();
        let ruleset = ruleset.clone();
        async move {
            let input = args.first().and_then(json_from_host).unwrap_or(Value::Object(Default::default()));
            match &target {
                ToolTarget::Mcp { server, tool } => match super::mcp::call_tool(server, tool, input).await {
                    Ok(result) => Ok(host_from_json(&result)),
                    Err(message) => Err(host_error(&message)),
                },
                ToolTarget::Builtin(name) => {
                    // Unattended (TS automation code run): the configured
                    // ruleset is evaluated with ManagedPolicy against the
                    // location statements; a `tool.use` deny carries its
                    // message, a forced policy ask is the exact unattended
                    // denial, and an unresolved ask stands in for allow
                    // (TS `Permission.Unattended` catch-all grant).
                    let statements = super::permission::statements_for(&root).await;
                    if super::runner::permission_is_denied(&ruleset, name, "*") {
                        return Err(host_error(&format!("Permission denied: {name}")));
                    }
                    match super::permission::tool_policy(&statements, name, &["*".to_owned()], None) {
                        Some(super::permission::PolicyDecision::Deny { message }) => {
                            return Err(host_error(&message));
                        }
                        Some(super::permission::PolicyDecision::Ask) => {
                            return Err(host_error(&super::permission::unattended_message(name)));
                        }
                        None => {}
                    }
                    let tools = super::runner::preview_tools_for_automation(&root, &ruleset);
                    let Some(tool) = tools.iter().find(|tool| tool.name() == name.as_str()) else {
                        return Err(host_error(&format!("Unknown Code Mode tool: {name}")));
                    };
                    let ctx = opencode_ai::ToolExecuteContext {
                        id: format!("autocall_{}", opencode_api::id::ascending()),
                        name: name.clone(),
                        namespace: None,
                        progress: None,
                    };
                    match super::runner::with_unattended(tool.execute_one(input, ctx)).await {
                        Ok(opencode_ai::ToolResultValue::Json { value }) => Ok(host_from_json(&value)),
                        Ok(opencode_ai::ToolResultValue::Text { value }) => {
                            Ok(HostValue::String(HostString::from(value.as_str())))
                        }
                        Ok(opencode_ai::ToolResultValue::Error { value }) => Err(host_error(&value)),
                        Ok(_) => Ok(HostValue::Null),
                        Err(failure) => Err(host_error(&failure.message)),
                    }
                }
            }
        }
    })
    .into()
}

/// Runs one automation program with `input` bindings and the resolved tools.
/// Errors carry the TS-shaped reason (compile/diagnostic/tool/decode).
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_program(
    code: &str,
    bindings: Value,
    tools: &[ResolvedTool],
    root: &str,
    ruleset: &opencode_api_types::PermissionRuleset,
    timeout_ms: Option<u64>,
) -> Result<CodeOutcome, String> {
    let mut namespaces: std::collections::BTreeMap<String, Vec<(HostString, HostValue)>> =
        std::collections::BTreeMap::new();
    let mut fields: Vec<(HostString, HostValue)> = Vec::new();
    for tool in tools {
        let host = tool_host(tool, root, ruleset);
        match &tool.target {
            ToolTarget::Builtin(name) => fields.push((HostString::from(name.as_str()), host)),
            ToolTarget::Mcp { server, .. } => {
                let leaf = tool.qualified.rsplit('.').next().unwrap_or(&tool.qualified).to_owned();
                namespaces.entry(server.clone()).or_default().push((HostString::from(leaf.as_str()), host));
            }
        }
    }
    for (server, ns_fields) in namespaces {
        fields.push((HostString::from(server.as_str()), HostValue::Object(ns_fields)));
    }
    let tools_value = HostValue::Object(fields);

    let runtime = Runtime::make()
        .offload(false)
        .limits(Limits { timeout_ms, max_source_bytes: Some(1 << 20), ..Limits::default() })
        .globals(move |_run| vec![("tools".to_owned(), tools_value.clone())]);
    let compiled = runtime.compile(code).map_err(|diag| diag.message_lossy().to_owned())?;
    let options = ProgramOptions::new().bindings([("input", Data::from_json(&bindings))]);
    let program = runtime.program(&compiled, &options);
    let outcome = program.run_async().await.map_err(|_| "interrupted".to_owned())?;
    if outcome.truncated {
        return Err("The automation's return value exceeded the 32768-byte output limit; return a smaller value".into());
    }
    let logs = outcome.log_lines();
    let output = (!logs.is_empty()).then(|| logs.join("\n"));
    let value = outcome.json().map_err(|diag| diag.message_lossy().to_owned())?;
    let mut decoded = decode_outcome(&value)
        .map_err(|message| format!("An automation must return nothing or {{ state?, done?, send? }}: {message}"))?;
    decoded.output = output;
    Ok(decoded)
}
