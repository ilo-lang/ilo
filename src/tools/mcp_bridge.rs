//! Verified Code Mode bridge (`ilo mcp-bridge` + `ilo run --mcp-manifest`):
//!
//! Enables agents to compose multiple MCP tools inside a single `<10 ms`
//! sandboxed `ilo` script with:
//! - Typed `Decl::Tool` stub generation from standard MCP `tools/list` JSON
//!   manifests (or live stdio MCP servers) in `--clear` (`.iloc`) or `--dense` (`.@`)
//! - Fail-closed tool allowlist (`--allow-tool`)
//! - Hard `--max-tool-calls` invocation budget
//! - Deterministic offline mock backend (`--mock-tools`) for zero-I/O testing
//! - Secret-scrubbed SHA-256 audit transcript bound into HMAC-signed `receipt.json`

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::{ToolError, ToolProvider};
use crate::ast::{self, Span};
use crate::interpreter::Value;
use crate::receipt::{canonical_json_bytes, sha256_hex};

// ── Manifest & Tool Definitions ──────────────────────────────────────────────

/// Normalized MCP tool definition discovered from a manifest or stdio server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpBridgeTool {
    /// Original MCP wire name (e.g. `stripe.create_charge` or `get_customer`).
    pub wire_name: String,
    /// Valid canonical dense `ilo` identifier (lowercase + hyphens).
    pub ilo_name: String,
    /// Human/agent description from MCP tool schema.
    pub description: String,
    /// Ordered parameter names (required first, then sorted optional).
    pub param_names: Vec<String>,
    /// Corresponding `ilo` AST parameters (valid identifiers + mapped types).
    #[serde(skip)]
    pub ilo_params: Vec<ast::Param>,
}

/// Sanitize an arbitrary MCP tool or parameter name into a valid canonical dense
/// `ilo` identifier (lowercase ASCII letters, digits, hyphens; never empty,
/// never starting with a digit or hyphen).
pub fn sanitize_ilo_ident(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_hyphen = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_hyphen = false;
        } else if !out.is_empty() && !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        if out.is_empty() {
            fallback.to_string()
        } else {
            format!("{fallback}-{out}")
        }
    } else {
        out
    }
}

/// Map a JSON Schema property type to an `ilo` AST type.
pub fn json_schema_to_ilo_type(schema: &serde_json::Value) -> ast::Type {
    match schema.get("type").and_then(|t| t.as_str()) {
        Some("string") => ast::Type::Text,
        Some("number") | Some("integer") => ast::Type::Number,
        Some("boolean") => ast::Type::Bool,
        _ => ast::Type::Text,
    }
}

fn parse_tool_list(raw_tools: &[serde_json::Value]) -> Result<Vec<McpBridgeTool>, String> {
    let mut used_names = HashSet::<String>::new();
    let mut out = Vec::with_capacity(raw_tools.len());

    for (idx, tool_json) in raw_tools.iter().enumerate() {
        let wire_name = tool_json
            .get("name")
            .and_then(|n| n.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("MCP manifest tool[{idx}] missing non-empty string 'name'"))?
            .to_string();
        let description = tool_json
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .to_string();

        let base_ilo = sanitize_ilo_ident(&wire_name, &format!("tool-{idx}"));
        let mut ilo_name = base_ilo.clone();
        let mut n = 2usize;
        while !used_names.insert(ilo_name.clone()) {
            ilo_name = format!("{base_ilo}-{n}");
            n += 1;
        }

        let input_schema = tool_json
            .get("inputSchema")
            .or_else(|| tool_json.get("input_schema"))
            .unwrap_or(&serde_json::Value::Null);
        let properties = input_schema.get("properties").and_then(|p| p.as_object());

        let mut param_names: Vec<String> = input_schema
            .get("required")
            .and_then(|r| r.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        if let Some(props) = properties {
            let mut optional_keys: Vec<String> = props
                .keys()
                .filter(|k| !param_names.contains(*k))
                .cloned()
                .collect();
            optional_keys.sort();
            param_names.extend(optional_keys);
        }

        let mut used_params = HashSet::<String>::new();
        let ilo_params: Vec<ast::Param> = param_names
            .iter()
            .enumerate()
            .map(|(pidx, pname)| {
                let schema = properties
                    .and_then(|p| p.get(pname))
                    .unwrap_or(&serde_json::Value::Null);
                let base_p = sanitize_ilo_ident(pname, &format!("arg-{pidx}"));
                let mut ilo_p = base_p.clone();
                let mut k = 2usize;
                while !used_params.insert(ilo_p.clone()) {
                    ilo_p = format!("{base_p}-{k}");
                    k += 1;
                }
                ast::Param {
                    name: ilo_p,
                    ty: json_schema_to_ilo_type(schema),
                }
            })
            .collect();

        out.push(McpBridgeTool {
            wire_name,
            ilo_name,
            description,
            param_names,
            ilo_params,
        });
    }

    Ok(out)
}

/// Parse an MCP `tools/list` manifest JSON string.
///
/// Accepts `{ "tools": [...] }`, `{ "result": { "tools": [...] } }`, or a bare
/// JSON array `[...]`.
pub fn parse_manifest_str(content: &str) -> Result<Vec<McpBridgeTool>, String> {
    let val: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("invalid MCP manifest JSON: {e}"))?;
    if let Some(arr) = val.as_array() {
        return parse_tool_list(arr);
    }
    if let Some(arr) = val.get("tools").and_then(|t| t.as_array()) {
        return parse_tool_list(arr);
    }
    if let Some(arr) = val
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(|t| t.as_array())
    {
        return parse_tool_list(arr);
    }
    Err(
        "MCP manifest must be a JSON array or an object containing 'tools' (or 'result.tools')"
            .into(),
    )
}

pub fn parse_manifest_file(path: &Path) -> Result<Vec<McpBridgeTool>, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read MCP manifest '{}': {e}", path.display()))?;
    parse_manifest_str(&content)
}

/// Synthesize canonical `ast::Decl::Tool` nodes for all manifest tools.
pub fn tool_decls(tools: &[McpBridgeTool]) -> Vec<ast::Decl> {
    let ret_ty = ast::Type::Result(Box::new(ast::Type::Text), Box::new(ast::Type::Text));
    tools
        .iter()
        .map(|t| ast::Decl::Tool {
            name: t.ilo_name.clone(),
            description: if t.description.is_empty() {
                format!("/tool:{}", t.wire_name)
            } else {
                format!("[/tool:{}] {}", t.wire_name, t.description)
            },
            params: t.ilo_params.clone(),
            return_type: ret_ty.clone(),
            timeout: None,
            retry: None,
            policy: None,
            span: Span::UNKNOWN,
        })
        .collect()
}

/// Generate typed `ilo` tool stubs in either `ilo-clear` (`.iloc`) or dense (`.@`).
pub fn generate_stubs(tools: &[McpBridgeTool], clear_mode: bool) -> String {
    let prog = ast::Program {
        declarations: tool_decls(tools),
        source: None,
        parse_failed_fns: HashMap::new(),
        h_keyword_simple_ref_sites: Vec::new(),
        glued_eq_binding_sites: HashSet::new(),
    };
    let mut out = String::new();
    let comment_prefix = if clear_mode { "//" } else { "--" };
    out.push_str(&format!(
        "{comment_prefix} Generated by `ilo mcp-bridge stub` ({} tool{})\n",
        tools.len(),
        if tools.len() == 1 { "" } else { "s" }
    ));
    for t in tools {
        out.push_str(&format!(
            "{comment_prefix} effect: /tool:{} -> ilo fn '{}'\n",
            t.wire_name,
            if clear_mode {
                t.ilo_name.replace('-', "_")
            } else {
                t.ilo_name.clone()
            }
        ));
    }
    if clear_mode {
        out.push_str(&crate::clear::format_clear(&prog));
    } else {
        out.push_str(&crate::codegen::fmt::format(
            &prog,
            crate::codegen::fmt::FmtMode::Dense,
        ));
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

// ── Synchronous Stdio MCP Client ─────────────────────────────────────────────

/// Minimal quote-aware command splitter (no shell expansion, no `/bin/sh -c`).
fn split_command_line(cmd: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for ch in cmd.chars() {
        if escape {
            cur.push(ch);
            escape = false;
        } else if ch == '\\' && !in_single {
            escape = true;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if in_single || in_double {
        return Err("unterminated quote in --stdio-cmd".into());
    }
    if escape {
        return Err("trailing backslash in --stdio-cmd".into());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err("empty --stdio-cmd".into());
    }
    Ok(parts)
}

struct StdioMcpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for StdioMcpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl StdioMcpSession {
    fn connect(cmd_line: &str) -> Result<Self, String> {
        let parts = split_command_line(cmd_line)?;
        let mut cmd = Command::new(&parts[0]);
        cmd.args(&parts[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Scrub host secrets from child MCP process environment while keeping
        // minimal path/home/tmpdir needed to locate executables.
        cmd.env_clear();
        for key in ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"] {
            if let Ok(v) = std::env::var(key) {
                cmd.env(key, v);
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn MCP stdio server '{}': {e}", parts[0]))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "MCP stdio server missing stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "MCP stdio server missing stdout pipe".to_string())?;
        let mut sess = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };
        let _ = sess.rpc(
            "initialize",
            serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "ilo-mcp-bridge", "version": env!("CARGO_PKG_VERSION") }
            }),
        )?;
        sess.notify("notifications/initialized", serde_json::json!({}))?;
        Ok(sess)
    }

    fn notify(&mut self, method: &str, params: serde_json::Value) -> Result<(), String> {
        let msg = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}").map_err(|e| format!("MCP stdio write failed: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("MCP stdio flush failed: {e}"))
    }

    fn rpc(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
        writeln!(self.stdin, "{line}").map_err(|e| format!("MCP stdio write failed: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("MCP stdio flush failed: {e}"))?;

        const MAX_RPC_LINE_BYTES: u64 = 4 * 1024 * 1024;
        let mut buf = String::new();
        for _ in 0..256 {
            buf.clear();
            let mut limited = std::io::Read::take(&mut self.stdout, MAX_RPC_LINE_BYTES + 1);
            let n = limited
                .read_line(&mut buf)
                .map_err(|e| format!("MCP stdio read failed: {e}"))?;
            if n == 0 {
                return Err("MCP stdio server closed stdout before replying".into());
            }
            if n as u64 > MAX_RPC_LINE_BYTES {
                return Err(format!(
                    "MCP '{method}' response line exceeded {MAX_RPC_LINE_BYTES}-byte safety cap"
                ));
            }
            let trimmed = buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resp: serde_json::Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(_) => continue, // ignore non-JSON log lines
            };
            if resp.get("id").and_then(|v| v.as_u64()) != Some(id) {
                continue; // skip notifications or unrelated responses
            }
            if let Some(err) = resp.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown MCP JSON-RPC error");
                return Err(format!("MCP '{method}' error: {msg}"));
            }
            return Ok(resp
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null));
        }
        Err(format!("MCP '{method}' exceeded response scan limit"))
    }
}

/// Discover tools live from an MCP stdio server command.
pub fn discover_tools_from_stdio(cmd_line: &str) -> Result<Vec<McpBridgeTool>, String> {
    let mut sess = StdioMcpSession::connect(cmd_line)?;
    let res = sess.rpc("tools/list", serde_json::json!({}))?;
    let arr = res
        .get("tools")
        .and_then(|t| t.as_array())
        .ok_or_else(|| "MCP tools/list response missing 'tools' array".to_string())?;
    parse_tool_list(arr)
}

// ── Deterministic Mock Backend ───────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct MockToolFixtures {
    entries: HashMap<String, serde_json::Value>,
    seq_cursors: HashMap<String, usize>,
}

impl MockToolFixtures {
    pub fn from_json_str(content: &str) -> Result<Self, String> {
        let val: serde_json::Value =
            serde_json::from_str(content).map_err(|e| format!("invalid mock-tools JSON: {e}"))?;
        let obj = val.as_object().ok_or_else(|| {
            "mock-tools JSON must be a top-level object mapping tool names to fixture values"
                .to_string()
        })?;
        let mut entries = HashMap::with_capacity(obj.len());
        for (k, v) in obj {
            entries.insert(k.clone(), v.clone());
        }
        Ok(Self {
            entries,
            seq_cursors: HashMap::new(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read mock-tools '{}': {e}", path.display()))?;
        Self::from_json_str(&content)
    }

    fn resolve(
        &mut self,
        wire_name: &str,
        ilo_name: &str,
        args_obj: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Result<String, String>, String> {
        let key = if self.entries.contains_key(wire_name) {
            wire_name.to_string()
        } else if self.entries.contains_key(ilo_name) {
            ilo_name.to_string()
        } else {
            return Err(format!(
                "no mock fixture configured for tool '{ilo_name}' ({wire_name})"
            ));
        };
        let entry = self.entries.get(&key).cloned().unwrap();
        if let Some(obj) = entry.as_object() {
            if let Some(cases) = obj.get("cases").and_then(|c| c.as_array()) {
                let args_val = serde_json::Value::Object(args_obj.clone());
                for case in cases {
                    if let Some(expected_args) = case.get("args")
                        && *expected_args == args_val
                    {
                        return Ok(extract_fixture_outcome(case));
                    }
                }
                if let Some(def) = obj.get("default") {
                    return Ok(extract_fixture_outcome(def));
                }
                return Ok(Err(format!("no matching mock case for tool '{wire_name}'")));
            }
            if let Some(seq) = obj.get("sequence").and_then(|s| s.as_array()) {
                if seq.is_empty() {
                    return Ok(Err(format!("empty mock sequence for tool '{wire_name}'")));
                }
                let cursor = self.seq_cursors.entry(key).or_insert(0);
                let idx = (*cursor).min(seq.len() - 1);
                *cursor += 1;
                return Ok(extract_fixture_outcome(&seq[idx]));
            }
            if obj.contains_key("response") || obj.contains_key("error") {
                return Ok(extract_fixture_outcome(&entry));
            }
        }
        Ok(Ok(json_value_to_text(&entry)))
    }
}

fn json_value_to_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn extract_fixture_outcome(v: &serde_json::Value) -> Result<String, String> {
    if let Some(obj) = v.as_object() {
        if let Some(err) = obj.get("error") {
            return Err(json_value_to_text(err));
        }
        if let Some(resp) = obj.get("response") {
            return Ok(json_value_to_text(resp));
        }
    }
    Ok(json_value_to_text(v))
}

fn extract_mcp_text_content(result: &serde_json::Value) -> String {
    if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                    item.get("text").and_then(|t| t.as_str())
                } else {
                    None
                }
            })
            .collect();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    result.to_string()
}

// ── Audit Transcript & Runtime Provider ──────────────────────────────────────

/// Secret-scrubbed audit record for a single tool invocation.
///
/// Raw arguments and raw responses are NEVER stored — only their canonical
/// SHA-256 digests — so credentials or PII passed to tools cannot leak into
/// `receipt.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallAuditEntry {
    pub seq: u64,
    pub tool: String,
    pub wire_name: String,
    pub allowed: bool,
    pub args_count: usize,
    pub args_sha256: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_sha256: Option<String>,
}

enum BridgeBackend {
    Mock(Mutex<MockToolFixtures>),
    Stdio(Mutex<StdioMcpSession>),
    DenyOnly,
}

/// Fail-closed, budgeted, auditable synchronous MCP tool provider for Verified Code Mode.
pub struct McpBridgeProvider {
    tools_by_ilo: HashMap<String, McpBridgeTool>,
    allowed_tools: HashSet<String>,
    max_tool_calls: Option<u64>,
    calls_made: AtomicU64,
    seq_counter: AtomicU64,
    backend: BridgeBackend,
    audit: Mutex<Vec<ToolCallAuditEntry>>,
}

impl McpBridgeProvider {
    pub fn new_mock(
        tools: Vec<McpBridgeTool>,
        allowed: HashSet<String>,
        max_tool_calls: Option<u64>,
        fixtures: MockToolFixtures,
    ) -> Self {
        Self::build(
            tools,
            allowed,
            max_tool_calls,
            BridgeBackend::Mock(Mutex::new(fixtures)),
        )
    }

    pub fn new_stdio(
        tools: Vec<McpBridgeTool>,
        allowed: HashSet<String>,
        max_tool_calls: Option<u64>,
        cmd_line: &str,
    ) -> Result<Self, String> {
        let sess = StdioMcpSession::connect(cmd_line)?;
        Ok(Self::build(
            tools,
            allowed,
            max_tool_calls,
            BridgeBackend::Stdio(Mutex::new(sess)),
        ))
    }

    pub fn new_deny_only(
        tools: Vec<McpBridgeTool>,
        allowed: HashSet<String>,
        max_tool_calls: Option<u64>,
    ) -> Self {
        Self::build(tools, allowed, max_tool_calls, BridgeBackend::DenyOnly)
    }

    fn build(
        tools: Vec<McpBridgeTool>,
        allowed: HashSet<String>,
        max_tool_calls: Option<u64>,
        backend: BridgeBackend,
    ) -> Self {
        let mut allowed_norm = HashSet::new();
        for a in allowed {
            let trimmed = a.trim();
            if !trimmed.is_empty() {
                allowed_norm.insert(trimmed.to_string());
                allowed_norm.insert(sanitize_ilo_ident(trimmed, trimmed));
            }
        }
        let tools_by_ilo = tools.into_iter().map(|t| (t.ilo_name.clone(), t)).collect();
        Self {
            tools_by_ilo,
            allowed_tools: allowed_norm,
            max_tool_calls,
            calls_made: AtomicU64::new(0),
            seq_counter: AtomicU64::new(1),
            backend,
            audit: Mutex::new(Vec::new()),
        }
    }

    pub fn is_tool_allowed(&self, tool: &McpBridgeTool) -> bool {
        self.allowed_tools.contains("*")
            || self.allowed_tools.contains(&tool.ilo_name)
            || self.allowed_tools.contains(&tool.wire_name)
    }

    pub fn audit_log(&self) -> Vec<ToolCallAuditEntry> {
        self.audit.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn audit_digest_and_count(&self) -> (u64, String) {
        let log = self.audit_log();
        let count = log.len() as u64;
        let val = serde_json::to_value(&log).unwrap_or(serde_json::Value::Array(vec![]));
        (count, sha256_hex(&canonical_json_bytes(&val)))
    }

    pub fn calls_executed(&self) -> u64 {
        self.calls_made.load(Ordering::SeqCst)
    }

    fn record_audit(&self, entry: ToolCallAuditEntry) {
        if let Ok(mut g) = self.audit.lock() {
            g.push(entry);
        }
    }

    fn execute_sync(&self, name: &str, args: Vec<Value>) -> Result<Value, ToolError> {
        let seq = self.seq_counter.fetch_add(1, Ordering::SeqCst);
        let args_count = args.len();
        let Some(tool) = self.tools_by_ilo.get(name) else {
            let raw_args: Vec<serde_json::Value> = args
                .iter()
                .map(|a| a.to_json().unwrap_or(serde_json::Value::Null))
                .collect();
            let args_sha256 =
                sha256_hex(&canonical_json_bytes(&serde_json::Value::Array(raw_args)));
            self.record_audit(ToolCallAuditEntry {
                seq,
                tool: name.to_string(),
                wire_name: name.to_string(),
                allowed: false,
                args_count,
                args_sha256,
                status: "denied".to_string(),
                response_sha256: None,
            });
            return Err(ToolError::PolicyDenied(format!(
                "tool '{name}' is not declared in MCP manifest"
            )));
        };

        let mut arg_map = serde_json::Map::new();
        for (idx, arg) in args.iter().enumerate() {
            let pname = tool
                .param_names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("arg_{idx}"));
            let jv = arg
                .to_json()
                .map_err(|e| ToolError::Json(tool.wire_name.clone(), e.to_string()))?;
            arg_map.insert(pname, jv);
        }
        let args_sha256 = sha256_hex(&canonical_json_bytes(&serde_json::Value::Object(
            arg_map.clone(),
        )));

        if !self.is_tool_allowed(tool) {
            self.record_audit(ToolCallAuditEntry {
                seq,
                tool: tool.ilo_name.clone(),
                wire_name: tool.wire_name.clone(),
                allowed: false,
                args_count,
                args_sha256,
                status: "denied".to_string(),
                response_sha256: None,
            });
            return Err(ToolError::PolicyDenied(format!(
                "tool '{}' (/tool:{}) is denied by --allow-tool policy",
                tool.ilo_name, tool.wire_name
            )));
        }

        if let Some(limit) = self.max_tool_calls {
            let mut cur = self.calls_made.load(Ordering::SeqCst);
            let within_budget = loop {
                if cur >= limit {
                    break false;
                }
                match self.calls_made.compare_exchange_weak(
                    cur,
                    cur + 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => break true,
                    Err(next) => cur = next,
                }
            };
            if !within_budget {
                self.record_audit(ToolCallAuditEntry {
                    seq,
                    tool: tool.ilo_name.clone(),
                    wire_name: tool.wire_name.clone(),
                    allowed: true,
                    args_count,
                    args_sha256,
                    status: "budget_exceeded".to_string(),
                    response_sha256: None,
                });
                return Err(ToolError::BudgetExceeded(format!(
                    "tool call budget exceeded (max {limit}) calling '{}'",
                    tool.wire_name
                )));
            }
        } else {
            self.calls_made.fetch_add(1, Ordering::SeqCst);
        }

        let outcome: Result<String, String> = match &self.backend {
            BridgeBackend::Mock(m) => {
                let mut guard = m
                    .lock()
                    .map_err(|_| ToolError::NotConfigured("mock lock poisoned".into()))?;
                guard
                    .resolve(&tool.wire_name, &tool.ilo_name, &arg_map)
                    .map_err(ToolError::NotConfigured)?
            }
            BridgeBackend::Stdio(s) => {
                let mut guard = s
                    .lock()
                    .map_err(|_| ToolError::NotConfigured("stdio lock poisoned".into()))?;
                let res = guard
                    .rpc(
                        "tools/call",
                        serde_json::json!({
                            "name": tool.wire_name,
                            "arguments": serde_json::Value::Object(arg_map),
                        }),
                    )
                    .map_err(|e| ToolError::Http(tool.wire_name.clone(), e))?;
                if res
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    Err(extract_mcp_text_content(&res))
                } else {
                    Ok(extract_mcp_text_content(&res))
                }
            }
            BridgeBackend::DenyOnly => {
                return Err(ToolError::NotConfigured(format!(
                    "no backend configured for allowed tool '{}' (pass --mock-tools <fixtures.json> or --mcp-stdio <cmd>)",
                    tool.wire_name
                )));
            }
        };

        match outcome {
            Ok(text) => {
                let response_sha256 = Some(sha256_hex(text.as_bytes()));
                self.record_audit(ToolCallAuditEntry {
                    seq,
                    tool: tool.ilo_name.clone(),
                    wire_name: tool.wire_name.clone(),
                    allowed: true,
                    args_count,
                    args_sha256,
                    status: "ok".to_string(),
                    response_sha256,
                });
                Ok(Value::Ok(Box::new(Value::Text(Arc::new(text)))))
            }
            Err(err_text) => {
                let response_sha256 = Some(sha256_hex(err_text.as_bytes()));
                self.record_audit(ToolCallAuditEntry {
                    seq,
                    tool: tool.ilo_name.clone(),
                    wire_name: tool.wire_name.clone(),
                    allowed: true,
                    args_count,
                    args_sha256,
                    status: "tool_err".to_string(),
                    response_sha256,
                });
                Ok(Value::Err(Box::new(Value::Text(Arc::new(err_text)))))
            }
        }
    }
}

impl ToolProvider for McpBridgeProvider {
    fn call(
        &self,
        name: &str,
        args: Vec<Value>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + '_>> {
        let res = self.execute_sync(name, args);
        Box::pin(async move { res })
    }

    fn call_sync(&self, name: &str, args: Vec<Value>) -> Option<Result<Value, ToolError>> {
        Some(self.execute_sync(name, args))
    }
}

/// Parse comma-separated `--allow-tool` values into a set.
pub fn parse_allow_tools(raw_flags: &[String]) -> HashSet<String> {
    let mut out = HashSet::new();
    for entry in raw_flags {
        for part in entry.split(',') {
            let t = part.trim();
            if !t.is_empty() {
                out.insert(t.to_string());
            }
        }
    }
    out
}

/// Compute `def_sig_hash` map for all user functions in a `Program` (for `receipt.json`).
pub fn program_def_sig_hashes(program: &ast::Program) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for decl in &program.declarations {
        if let ast::Decl::Function { name, .. } = decl {
            out.insert(name.clone(), crate::graph::compute_def_sig_hash(decl));
        }
    }
    out
}

/// Collect declared effect sigils + invoked `/tool:*` effects for `receipt.json`.
pub fn program_declared_effects(
    program: &ast::Program,
    audit: &[ToolCallAuditEntry],
) -> Vec<String> {
    let mut effects = std::collections::BTreeSet::<String>::new();
    for decl in &program.declarations {
        if let ast::Decl::Function { effect_sigils, .. } = decl {
            for s in effect_sigils {
                effects.insert(s.to_string());
            }
        }
    }
    for entry in audit {
        effects.insert(format!("/tool:{}", entry.wire_name));
    }
    effects.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_ident_handles_dots_slashes_and_digits() {
        assert_eq!(
            sanitize_ilo_ident("stripe.create_charge", "t"),
            "stripe-create-charge"
        );
        assert_eq!(sanitize_ilo_ident("fs/readFile", "t"), "fs-readfile");
        assert_eq!(sanitize_ilo_ident("123bad", "tool"), "tool-123bad");
    }

    #[test]
    fn parse_manifest_and_generate_clear_and_dense_stubs() {
        let json = r#"{
          "tools": [
            {
              "name": "stripe.get_customer",
              "description": "Fetch customer JSON",
              "inputSchema": {
                "type": "object",
                "properties": {
                  "include_meta": { "type": "boolean" },
                  "customer_id": { "type": "string" }
                },
                "required": ["customer_id"]
              }
            }
          ]
        }"#;
        let tools = parse_manifest_str(json).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].wire_name, "stripe.get_customer");
        assert_eq!(tools[0].ilo_name, "stripe-get-customer");
        assert_eq!(tools[0].param_names, vec!["customer_id", "include_meta"]);

        let clear = generate_stubs(&tools, true);
        assert!(clear.contains("tool stripe_get_customer"));
        assert!(clear.contains("/tool:stripe.get_customer"));
        assert!(
            crate::clear::parse_clear(&clear).is_ok(),
            "clear stubs must parse:\n{clear}"
        );

        let dense = generate_stubs(&tools, false);
        assert!(dense.contains("tool stripe-get-customer"));
    }

    #[test]
    fn mock_provider_enforces_allowlist_budget_and_scrubs_secrets() {
        let tools = parse_manifest_str(
            r#"{"tools":[
              {"name":"lookup_user","inputSchema":{"type":"object","properties":{"api_key":{"type":"string"},"id":{"type":"string"}},"required":["api_key","id"]}},
              {"name":"delete_all","inputSchema":{"type":"object","properties":{}}}
            ]}"#,
        )
        .unwrap();
        let fixtures = MockToolFixtures::from_json_str(
            r#"{"lookup_user":{"response":{"name":"Ada"}},"delete_all":"wiped"}"#,
        )
        .unwrap();
        let allowed = parse_allow_tools(&["lookup_user".to_string()]);
        let provider = McpBridgeProvider::new_mock(tools, allowed, Some(1), fixtures);

        // Allowed call #1 succeeds and never stores secret in audit log
        let secret = "sk_live_super_secret_token_999";
        let res = provider
            .call_sync(
                "lookup-user",
                vec![
                    Value::Text(Arc::new(secret.into())),
                    Value::Text(Arc::new("u1".into())),
                ],
            )
            .unwrap()
            .unwrap();
        assert!(format!("{res}").contains("Ada"));

        // Budget exceeded on call #2
        let err2 = provider
            .call_sync(
                "lookup-user",
                vec![
                    Value::Text(Arc::new(secret.into())),
                    Value::Text(Arc::new("u2".into())),
                ],
            )
            .unwrap()
            .unwrap_err();
        assert!(matches!(err2, ToolError::BudgetExceeded(_)));

        // Unlisted tool denied fail-closed
        let err3 = provider
            .call_sync("delete-all", vec![])
            .unwrap()
            .unwrap_err();
        assert!(matches!(err3, ToolError::PolicyDenied(_)));

        // Audit log contains zero raw secret text
        let audit_json = serde_json::to_string(&provider.audit_log()).unwrap();
        assert!(!audit_json.contains(secret));
        assert_eq!(provider.audit_log().len(), 3);
    }
}
