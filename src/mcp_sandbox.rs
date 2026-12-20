//! Zero-Docker `ilo_sandbox_run` tool for the `ilo mcp` JSON-RPC 2.0 stdio server.
//!
//! Runs untrusted or agent-authored `ilo` code in isolated child `ilo` subprocesses
//! (never in-process, so stdout never corrupts the MCP stdio pipe and `--max-steps`
//! aborts cannot terminate the MCP server), enforcing:
//! - `--sandbox` fail-closed capability enforcement (all side effects denied unless
//!   explicitly enabled via `allow_fs`, `allow_env`, `allow_http`, `allow_net`, `allow_io`)
//! - `--strict` blocking static verification (`ILO-W030`, `ILO-W051`, `ILO-W060`, default `true`)
//! - `--max-steps` deterministic step budget (`ILO-R018`, default `100000`)
//! - Optional `--cross-engine` dual-oracle shadow-test verification (`ILO-R703`)
//! - External-key HMAC verification receipts (`ILO-R701` fail-closed on in-project keys)

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use sha2::{Digest, Sha256};

use crate::ast;
use crate::caps::Caps;
use crate::lexer;
use crate::parser;
use crate::receipt;
use crate::sig_wire::{self, DualRenderFormat, ExecutionFrame, FactEntry, FixPlanEntry};

pub const DEFAULT_MAX_STEPS: u64 = 100_000;
pub const DEFAULT_MAX_INLINE_TOKENS: usize = 1_500;

/// Estimate token count conservatively for CCR spill gating.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.len().div_ceil(4).max(text.split_whitespace().count())
}

/// Resolve `~/.ilo/ccr` (creating with `0700` on Unix) respecting `$HOME`.
fn ccr_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(".ilo").join("ccr");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create CCR dir '{}': {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Auto-CCR: when `full_stdout` exceeds `max_inline_tokens`, spill exact
/// verbatim bytes to `~/.ilo/ccr/<sha256>.out` (`0600`) and return a compact
/// head/tail/metadata preview alongside the structured CCR pointer object.
pub fn maybe_spill_ccr(full_stdout: &str, max_inline_tokens: usize) -> (String, Option<Value>) {
    let est = estimate_tokens(full_stdout);
    if max_inline_tokens == 0 || est <= max_inline_tokens {
        return (full_stdout.to_string(), None);
    }

    let mut hasher = Sha256::new();
    hasher.update(full_stdout.as_bytes());
    let sha256 = hex::encode(hasher.finalize());

    let ccr_path = match ccr_dir() {
        Ok(dir) => {
            let p = dir.join(format!("{sha256}.out"));
            if std::fs::write(&p, full_stdout.as_bytes()).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
                }
                p
            } else {
                return (full_stdout.to_string(), None);
            }
        }
        Err(_) => return (full_stdout.to_string(), None),
    };

    let all_lines: Vec<&str> = full_stdout.lines().collect();
    let total_lines = all_lines.len();
    let head_n = total_lines.min(15);
    let head: Vec<String> = all_lines[..head_n]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let tail: Vec<String> = if total_lines > head_n {
        let start = total_lines.saturating_sub(10).max(head_n);
        all_lines[start..]
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        Vec::new()
    };

    let path_str = ccr_path.to_string_lossy().into_owned();
    let mut preview = format!(
        "[CCR spilled: {} lines, {} bytes (~{} tokens > {} limit) -> {} sha256={}]\n",
        total_lines,
        full_stdout.len(),
        est,
        max_inline_tokens,
        path_str,
        &sha256[..16]
    );
    preview.push_str("--- head ---\n");
    preview.push_str(&head.join("\n"));
    if !tail.is_empty() {
        preview.push_str("\n--- tail ---\n");
        preview.push_str(&tail.join("\n"));
    }

    let ccr_obj = serde_json::json!({
        "spilled": true,
        "path": path_str,
        "sha256": sha256,
        "bytes": full_stdout.len(),
        "lines": total_lines,
        "estimated_tokens": est,
        "max_inline_tokens": max_inline_tokens,
        "head": head,
        "tail": tail,
    });
    (preview, Some(ccr_obj))
}

/// MCP `tools/list` tool descriptor for `ilo_sandbox_run`.
pub fn tool_schema() -> Value {
    serde_json::json!({
        "name": "ilo_sandbox_run",
        "description": "Execute ilo code in a zero-Docker fail-closed capability sandbox with --strict static verification, shadow test execution (optional --cross-engine dual-oracle), #observe capture, deterministic --max-steps budget, and optional external-key HMAC verification receipts.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "ilo source code to check, test, and run"
                },
                "strict": {
                    "type": "boolean",
                    "default": true,
                    "description": "Enforce blocking --strict static verification (ILO-W030, ILO-W051, ILO-W060)"
                },
                "cross_engine": {
                    "type": "boolean",
                    "default": false,
                    "description": "Run shadow tests across interp + vm (+ jit when eligible), failing closed with ILO-R703 on any divergence"
                },
                "allow_fs": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow filesystem read/write effects inside sandbox (default: denied)"
                },
                "allow_env": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow environment variable reads inside sandbox (default: denied)"
                },
                "allow_http": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow HTTP requests inside sandbox (default: denied)"
                },
                "allow_net": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow network access inside sandbox (default: denied)"
                },
                "allow_io": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow stdin I/O inside sandbox (default: denied)"
                },
                "ro_dir": {
                    "type": "string",
                    "description": "Comma-separated read-only directories (canonicalized; writes denied)"
                },
                "rw_dir": {
                    "type": "string",
                    "description": "Comma-separated read-write directories (canonicalized)"
                },
                "max_steps": {
                    "type": "integer",
                    "default": DEFAULT_MAX_STEPS,
                    "minimum": 1,
                    "description": "Deterministic execution step budget (aborts fail-closed with ILO-R018 when exceeded)"
                },
                "max_inline_tokens": {
                    "type": "integer",
                    "default": DEFAULT_MAX_INLINE_TOKENS,
                    "minimum": 1,
                    "description": "Auto-CCR threshold: stdout exceeding this token estimate spills verbatim to ~/.ilo/ccr/<sha256>.out"
                },
                "format": {
                    "type": "string",
                    "enum": ["json", "wire_human", "sdsl"],
                    "default": "json",
                    "description": "Output representation: structured json (default), sig-dsl wire_human Markdown projection, or sdsl binary frame + wire_human"
                },
                "receipt_path": {
                    "type": "string",
                    "description": "Optional path to write an HMAC-signed verification receipt (also persists matching source snapshot so `ilo receipt verify` validates cleanly)"
                },
                "key_path": {
                    "type": "string",
                    "description": "Optional path to external HMAC key file (MUST reside outside the project/repo directory; refused fail-closed with ILO-R701 otherwise)"
                }
            },
            "required": ["code"]
        }
    })
}

/// Structured output returned by `ilo_sandbox_run`.
#[derive(Debug, Clone)]
pub struct SandboxRunPayload {
    pub ok: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub observations: Vec<Value>,
    pub obligations: Vec<Value>,
    pub tests_passed: usize,
    pub engines_verified: Vec<String>,
    pub diagnostics: Vec<Value>,
    pub receipt: Option<Value>,
    pub receipt_path: Option<String>,
    pub ccr: Option<Value>,
    pub format: DualRenderFormat,
    pub wire_human: Option<String>,
    pub sdsl_base64: Option<String>,
}

impl SandboxRunPayload {
    pub fn to_json(&self) -> Value {
        let mut obj = serde_json::json!({
            "ok": self.ok,
            "exit_code": self.exit_code,
            "stdout": self.stdout,
            "observations": self.observations,
            "obligations": self.obligations,
            "tests_passed": self.tests_passed,
            "engines_verified": self.engines_verified,
            "diagnostics": self.diagnostics,
            "receipt": self.receipt,
            "receipt_path": self.receipt_path,
        });
        if let Some(ref ccr) = self.ccr {
            obj["ccr"] = ccr.clone();
        }
        if let Some(ref wh) = self.wire_human {
            obj["wire_human"] = Value::String(wh.clone());
        }
        if let Some(ref sdsl) = self.sdsl_base64 {
            obj["sdsl_base64"] = Value::String(sdsl.clone());
        }
        obj
    }

    pub fn to_mcp_tool_result(&self) -> Value {
        let payload = self.to_json();
        let text = if self.format == DualRenderFormat::WireHuman
            && let Some(ref md) = self.wire_human
        {
            md.clone()
        } else {
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
        };
        serde_json::json!({
            "content": [{"type": "text", "text": text}],
            "structuredContent": payload,
            "isError": !self.ok,
        })
    }

    fn error_single(code: &str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            exit_code: 1,
            stdout: String::new(),
            observations: Vec::new(),
            obligations: Vec::new(),
            tests_passed: 0,
            engines_verified: Vec::new(),
            diagnostics: vec![serde_json::json!({
                "severity": "error",
                "code": code,
                "message": message.into(),
            })],
            receipt: None,
            receipt_path: None,
            ccr: None,
            format: DualRenderFormat::Json,
            wire_human: None,
            sdsl_base64: None,
        }
    }

    fn attach_dual_render(&mut self) {
        if self.format == DualRenderFormat::Json {
            return;
        }
        let mut active_facts = vec![
            FactEntry {
                key: "tests_passed".into(),
                value: self.tests_passed.to_string(),
            },
            FactEntry {
                key: "engines_verified".into(),
                value: if self.engines_verified.is_empty() {
                    "none".into()
                } else {
                    self.engines_verified.join(",")
                },
            },
        ];
        if self.ccr.is_some() {
            active_facts.push(FactEntry {
                key: "ccr_spilled".into(),
                value: "true".into(),
            });
        }
        let fix_plan: Vec<FixPlanEntry> = self
            .diagnostics
            .iter()
            .map(|d| FixPlanEntry {
                code: d
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ILO-DIAG")
                    .to_string(),
                message: d
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                hint: d.get("hint").and_then(|v| v.as_str()).map(String::from),
            })
            .collect();
        let receipt_digest = self
            .receipt
            .as_ref()
            .and_then(|r| r.get("hmac_sha256"))
            .and_then(|v| v.as_str())
            .map(String::from);

        let frame = ExecutionFrame {
            schema: sig_wire::SCHEMA_ILO_EXEC_V1.to_string(),
            ok: self.ok,
            exit_code: self.exit_code,
            active_facts,
            superseded: if self.ccr.is_some() {
                vec!["raw_stdout_inline".into()]
            } else {
                vec![]
            },
            observations: self.observations.clone(),
            fix_plan,
            ccr: self.ccr.clone(),
            receipt_digest,
            stdout_preview: self.stdout.clone(),
        };
        self.wire_human = Some(sig_wire::render_wire_human(&frame));
        if self.format == DualRenderFormat::Sdsl {
            self.sdsl_base64 = sig_wire::encode_sdsl_base64(&frame).ok();
        }
    }
}

fn parse_dir_flag(args: &Value, key: &str) -> Option<String> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(","))
            }
        }
        _ => None,
    }
}

fn parse_allow_flag(args: &Value, key: &str) -> Option<String> {
    match args.get(key) {
        Some(Value::Bool(true)) => Some("*".to_string()),
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

/// Parse stderr lines emitted by `ilo check --json` / `ilo run --json` /
/// `runtime_guard::abort_with` into normalized diagnostic JSON objects.
fn parse_stderr_diagnostics(stderr: &str) -> Vec<Value> {
    let mut diags = Vec::new();
    for raw_line in stderr.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(line) {
            if let Some(err_obj) = val.get("error").and_then(|e| e.as_object()) {
                let mut norm = serde_json::json!({
                    "severity": "error",
                    "code": err_obj.get("code").cloned().unwrap_or(Value::Null),
                    "message": err_obj.get("message").cloned().unwrap_or_else(|| Value::String(line.to_string())),
                });
                if let Some(hint) = err_obj.get("hint") {
                    norm["hint"] = hint.clone();
                }
                diags.push(norm);
                continue;
            }
            if val.is_object() {
                diags.push(val);
                continue;
            }
        }
        // Fallback: extract `error[ILO-...]: ...` if plain text.
        if let Some(rest) = line.strip_prefix("error[")
            && let Some((code, msg)) = rest.split_once("]:")
        {
            diags.push(serde_json::json!({
                "severity": "error",
                "code": code.trim(),
                "message": msg.trim(),
            }));
            continue;
        }
        diags.push(serde_json::json!({
            "severity": "error",
            "message": line,
        }));
    }
    diags
}

/// Extract an `ILO-...` diagnostic code if embedded in a message string.
fn extract_ilo_code(msg: &str) -> Option<String> {
    let idx = msg.find("ILO-")?;
    let rest = &msg[idx..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// Parse source into an AST and determine whether it defines a runnable 0-arg
/// entry point (`main` with 0 params — including synthetic script-mode `main` —
/// or a single 0-arg user function).
fn parse_for_entry_and_receipt(source: &str) -> Option<(ast::Program, bool)> {
    let tokens = lexer::lex(source).ok()?;
    let spans: Vec<(lexer::Token, ast::Span)> = tokens
        .into_iter()
        .map(|(t, r)| {
            (
                t,
                ast::Span {
                    start: r.start,
                    end: r.end,
                },
            )
        })
        .collect();
    let (mut program, parse_errors) = parser::parse(spans);
    if !parse_errors.is_empty() {
        return None;
    }
    ast::resolve_aliases(&mut program);
    ast::desugar_dot_var_index(&mut program);

    let user_fns: Vec<(&str, usize)> = program
        .declarations
        .iter()
        .filter_map(|d| match d {
            ast::Decl::Function { name, params, .. } if !name.starts_with("__") => {
                Some((name.as_str(), params.len()))
            }
            _ => None,
        })
        .collect();

    let has_runnable_entry = user_fns
        .iter()
        .any(|(n, arity)| *n == "main" && *arity == 0)
        || (user_fns.len() == 1 && user_fns[0].1 == 0);

    Some((program, has_runnable_entry))
}

/// Derive a sibling source snapshot path next to `receipt_path` so that
/// `ilo receipt verify <receipt_path> --key <key_path>` can re-hash both
/// source bytes and AST artefact without `--file`.
fn snapshot_source_path_for_receipt(receipt_path: &Path) -> PathBuf {
    let parent = receipt_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = receipt_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("sandbox");
    parent.join(format!("{stem}.source.@"))
}

/// Format an `ilo run --json` `ok` value back into human-readable stdout text.
fn format_ok_value(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Execute `ilo_sandbox_run` and return the MCP `tools/call` response JSON.
pub fn execute_sandbox_run(args: &Value, ilo_exe: &Path) -> Value {
    run_sandbox(args, ilo_exe).to_mcp_tool_result()
}

/// Core implementation returning the typed [`SandboxRunPayload`].
pub fn run_sandbox(args: &Value, ilo_exe: &Path) -> SandboxRunPayload {
    let Some(code) = args.get("code").and_then(|v| v.as_str()) else {
        return SandboxRunPayload::error_single("ILO-P002", "missing required 'code' string");
    };
    if code.trim().is_empty() {
        return SandboxRunPayload::error_single("ILO-P002", "'code' must not be empty");
    }

    let strict = args.get("strict").and_then(|v| v.as_bool()).unwrap_or(true);
    let cross_engine = args
        .get("cross_engine")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let allow_fs = parse_allow_flag(args, "allow_fs");
    let allow_env = parse_allow_flag(args, "allow_env");
    let allow_http = parse_allow_flag(args, "allow_http");
    let allow_net = parse_allow_flag(args, "allow_net");
    let allow_io = parse_allow_flag(args, "allow_io");
    let ro_dir = parse_dir_flag(args, "ro_dir");
    let rw_dir = parse_dir_flag(args, "rw_dir");
    let format = DualRenderFormat::parse(args.get("format").and_then(|v| v.as_str()));
    let max_inline_tokens: usize = match args.get("max_inline_tokens") {
        None | Some(Value::Null) => DEFAULT_MAX_INLINE_TOKENS,
        Some(v) => v
            .as_u64()
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_INLINE_TOKENS),
    };

    let max_steps: u64 = match args.get("max_steps") {
        None | Some(Value::Null) => DEFAULT_MAX_STEPS,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 1 => n as u64,
            _ => {
                return SandboxRunPayload::error_single(
                    "ILO-R018",
                    "max_steps must be a positive integer >= 1",
                );
            }
        },
    };

    let receipt_path: Option<PathBuf> = args
        .get("receipt_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let key_path: Option<PathBuf> = args
        .get("key_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let scratch_dir = match tempfile::TempDir::new() {
        Ok(d) => d,
        Err(e) => {
            return SandboxRunPayload::error_single(
                "ILO-R009",
                format!("failed to create sandbox scratch dir: {e}"),
            );
        }
    };

    let (source_path, snapshot_path) = if let Some(ref rp) = receipt_path {
        let snap = snapshot_source_path_for_receipt(rp);
        (snap.clone(), Some(snap))
    } else {
        (scratch_dir.path().join("sandbox.@"), None)
    };

    let cleanup_snapshot = |snap: &Option<PathBuf>| {
        if let Some(p) = snap {
            let _ = std::fs::remove_file(p);
        }
    };

    // Enforce external-key boundary (ILO-R701) fail-closed BEFORE executing code.
    let cwd = std::env::current_dir().ok();
    if let Some(ref kp) = key_path {
        if let Err(e) = receipt::enforce_external_key_boundary_with_extra_root(
            kp,
            Some(&source_path),
            cwd.as_deref(),
        ) {
            return SandboxRunPayload::error_single(e.code, e.message);
        }
    } else if receipt_path.is_some()
        && let Ok((resolved_key, _)) = receipt::resolve_key_path(None)
        && let Err(e) = receipt::enforce_external_key_boundary_with_extra_root(
            &resolved_key,
            Some(&source_path),
            cwd.as_deref(),
        )
    {
        return SandboxRunPayload::error_single(e.code, e.message);
    }

    if let Some(parent) = source_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return SandboxRunPayload::error_single(
            "ILO-R009",
            format!("failed to create snapshot parent dir: {e}"),
        );
    }
    if let Err(e) = std::fs::write(&source_path, code) {
        return SandboxRunPayload::error_single(
            "ILO-R009",
            format!("failed to write sandbox source file: {e}"),
        );
    }

    // Build shared sandbox CLI flags.
    let mut sandbox_flags: Vec<String> = vec![
        "--sandbox".to_string(),
        "--max-steps".to_string(),
        max_steps.to_string(),
    ];
    if strict {
        sandbox_flags.push("--strict".to_string());
    }
    if let Some(ref v) = allow_fs {
        sandbox_flags.push(format!("--allow-fs={v}"));
    }
    if let Some(ref v) = allow_env {
        sandbox_flags.push(format!("--allow-env={v}"));
    }
    if let Some(ref v) = allow_http {
        sandbox_flags.push(format!("--allow-http={v}"));
    }
    if let Some(ref v) = allow_net {
        sandbox_flags.push(format!("--allow-net={v}"));
    }
    if let Some(ref v) = allow_io {
        sandbox_flags.push(format!("--allow-io={v}"));
    }
    if let Some(ref v) = ro_dir {
        sandbox_flags.push(format!("--ro-dir={v}"));
    }
    if let Some(ref v) = rw_dir {
        sandbox_flags.push(format!("--rw-dir={v}"));
    }

    // Phase 1: `ilo check` (static verification + shadow tests, optional --cross-engine).
    let summary_path = scratch_dir.path().join("check_summary.json");
    let mut check_cmd = Command::new(ilo_exe);
    check_cmd
        .arg("check")
        .arg(&source_path)
        .arg("--json")
        .args(&sandbox_flags)
        .arg("--summary-out")
        .arg(&summary_path);
    if cross_engine {
        check_cmd.arg("--cross-engine");
    }

    let check_out = match check_cmd.output() {
        Ok(o) => o,
        Err(e) => {
            cleanup_snapshot(&snapshot_path);
            return SandboxRunPayload::error_single(
                "ILO-R009",
                format!("failed to spawn ilo check subprocess: {e}"),
            );
        }
    };

    let mut diagnostics = parse_stderr_diagnostics(&String::from_utf8_lossy(&check_out.stderr));
    let mut observations: Vec<Value> = Vec::new();
    let mut obligations: Vec<Value> = Vec::new();
    let mut stdout_lines: Vec<String> = Vec::new();
    let mut tests_passed: usize = 0;
    let mut engines_verified: Vec<String> = Vec::new();
    let mut test_transcript: Vec<Value> = Vec::new();

    if let Ok(summary_raw) = std::fs::read_to_string(&summary_path)
        && let Ok(summary) = serde_json::from_str::<Value>(&summary_raw)
    {
        tests_passed = summary["tests_passed"].as_u64().unwrap_or(0) as usize;
        if let Some(ev) = summary["engines_verified"].as_array() {
            engines_verified = ev
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
        if let Some(tr) = summary["test_transcript"].as_array() {
            test_transcript = tr.clone();
        }
        if let Some(obs) = summary["observations"].as_array() {
            observations.extend(obs.iter().cloned());
        }
        if let Some(obls) = summary["obligations"].as_array() {
            obligations.extend(obls.iter().cloned());
        }
    }

    // Collect any non-observe stdout lines emitted during shadow test execution.
    for line in String::from_utf8_lossy(&check_out.stdout).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if v.get("kind").and_then(|k| k.as_str()) == Some("observe") {
                if !summary_path.exists() {
                    observations.push(v);
                }
                continue;
            }
            if v.get("kind").and_then(|k| k.as_str()) == Some("contract_obligations") {
                if obligations.is_empty()
                    && let Some(arr) = v.get("obligations").and_then(|o| o.as_array())
                {
                    obligations.extend(arr.iter().cloned());
                }
                continue;
            }
        }
        stdout_lines.push(line.to_string());
    }

    if !check_out.status.success() {
        cleanup_snapshot(&snapshot_path);
        let mut p = SandboxRunPayload {
            ok: false,
            exit_code: check_out.status.code().unwrap_or(1),
            stdout: stdout_lines.join("\n"),
            observations,
            obligations,
            tests_passed,
            engines_verified: Vec::new(),
            diagnostics,
            receipt: None,
            receipt_path: None,
            ccr: None,
            format,
            wire_human: None,
            sdsl_base64: None,
        };
        p.attach_dual_render();
        return p;
    }

    // Parse AST to determine whether a 0-arg entry (`main` / script / single 0-arg fn) exists
    // and to support receipt hashing.
    let Some((parsed_program, has_runnable_entry)) = parse_for_entry_and_receipt(code) else {
        cleanup_snapshot(&snapshot_path);
        return SandboxRunPayload::error_single(
            "ILO-P001",
            "failed to re-parse verified sandbox source",
        );
    };

    // Phase 2: Execute runnable entry point (`main` / script) if present.
    if has_runnable_entry {
        let mut run_cmd = Command::new(ilo_exe);
        run_cmd
            .arg("run")
            .arg(&source_path)
            .arg("--json")
            .arg("--no-hints")
            .args(&sandbox_flags);

        let run_out = match run_cmd.output() {
            Ok(o) => o,
            Err(e) => {
                cleanup_snapshot(&snapshot_path);
                return SandboxRunPayload::error_single(
                    "ILO-R009",
                    format!("failed to spawn ilo run subprocess: {e}"),
                );
            }
        };

        diagnostics.extend(parse_stderr_diagnostics(&String::from_utf8_lossy(
            &run_out.stderr,
        )));

        let run_stdout_raw = String::from_utf8_lossy(&run_out.stdout);
        let raw_lines: Vec<&str> = run_stdout_raw.lines().collect();
        // Locate trailing `{"schemaVersion": 1, ...}` JSON envelope if emitted.
        let envelope_idx = raw_lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .and_then(|idx| {
                serde_json::from_str::<Value>(raw_lines[idx].trim())
                    .ok()
                    .filter(|v| v.get("schemaVersion").is_some())
                    .map(|v| (idx, v))
            });

        if let Some((idx, env_val)) = envelope_idx {
            for line in &raw_lines[..idx] {
                stdout_lines.push((*line).to_string());
            }
            if let Some(obs_arr) = env_val.get("observations").and_then(|o| o.as_array()) {
                observations.extend(obs_arr.iter().cloned());
            }
            if let Some(err_obj) = env_val.get("error") {
                let err_val = err_obj.get("value").unwrap_or(err_obj);
                let err_msg = err_val
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| err_val.to_string());
                let code = extract_ilo_code(&err_msg).unwrap_or_else(|| "ILO-R009".to_string());
                diagnostics.push(serde_json::json!({
                    "severity": "error",
                    "code": code,
                    "phase": err_obj.get("phase").and_then(|p| p.as_str()).unwrap_or("program"),
                    "message": err_msg,
                }));
            } else if let Some(ok_val) = env_val.get("ok")
                && let Some(formatted) = format_ok_value(ok_val)
            {
                stdout_lines.push(formatted);
            }
        } else {
            for line in raw_lines {
                if !line.is_empty() {
                    stdout_lines.push(line.to_string());
                }
            }
        }

        if !run_out.status.success() {
            cleanup_snapshot(&snapshot_path);
            let mut p = SandboxRunPayload {
                ok: false,
                exit_code: run_out.status.code().unwrap_or(1),
                stdout: stdout_lines.join("\n"),
                observations,
                obligations,
                tests_passed,
                engines_verified,
                diagnostics,
                receipt: None,
                receipt_path: None,
                ccr: None,
                format,
                wire_human: None,
                sdsl_base64: None,
            };
            p.attach_dual_render();
            return p;
        }
    }

    // Phase 3: Mint HMAC verification receipt when requested or when an
    // existing valid external key is available.
    let caps = Caps::from_cli_flags_with_dirs(
        true,
        allow_http.as_deref(),
        allow_fs.as_deref(),
        allow_net.as_deref(),
        allow_io.as_deref(),
        allow_env.as_deref(),
        None,
        None,
        None,
        ro_dir.as_deref(),
        rw_dir.as_deref(),
    );
    let receipt_input = receipt::ReceiptInput {
        source_path: &source_path,
        source_bytes: code.as_bytes(),
        program: &parsed_program,
        tests_passed,
        test_transcript: &test_transcript,
        caps: caps.as_ref(),
        max_steps,
        strict_mode: strict,
        engines_verified: &engines_verified,
    };

    let joined_stdout = stdout_lines.join("\n");
    let (signed_receipt, out_receipt_path) = if let Some(ref rp) = receipt_path {
        let minted = receipt::sign_receipt_in_memory(&receipt_input, key_path.as_deref(), true)
            .and_then(|mut r| {
                receipt::bind_runtime_outputs_and_resign(
                    &mut r,
                    &joined_stdout,
                    &observations,
                    key_path.as_deref(),
                    cwd.as_deref(),
                )?;
                let pretty = serde_json::to_string_pretty(&r).map_err(|e| {
                    receipt::ReceiptError::verify_failed(format!(
                        "failed to format receipt JSON: {e}"
                    ))
                })?;
                if let Some(parent) = rp.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        receipt::ReceiptError::verify_failed(format!(
                            "cannot create receipt parent dir '{}': {e}",
                            parent.display()
                        ))
                    })?;
                }
                std::fs::write(rp, format!("{pretty}\n")).map_err(|e| {
                    receipt::ReceiptError::verify_failed(format!(
                        "cannot write receipt '{}': {e}",
                        rp.display()
                    ))
                })?;
                Ok(r)
            });
        match minted {
            Ok(r) => (
                serde_json::to_value(&r).ok(),
                Some(rp.to_string_lossy().into_owned()),
            ),
            Err(e) => {
                cleanup_snapshot(&snapshot_path);
                diagnostics.push(serde_json::json!({
                    "severity": "error",
                    "code": e.code,
                    "message": e.message,
                }));
                let mut p = SandboxRunPayload {
                    ok: false,
                    exit_code: 1,
                    stdout: joined_stdout,
                    observations,
                    obligations,
                    tests_passed,
                    engines_verified,
                    diagnostics,
                    receipt: None,
                    receipt_path: None,
                    ccr: None,
                    format,
                    wire_human: None,
                    sdsl_base64: None,
                };
                p.attach_dual_render();
                return p;
            }
        }
    } else if let Some(ref kp) = key_path {
        let minted =
            receipt::sign_receipt_in_memory(&receipt_input, Some(kp), false).and_then(|mut r| {
                receipt::bind_runtime_outputs_and_resign(
                    &mut r,
                    &joined_stdout,
                    &observations,
                    Some(kp),
                    cwd.as_deref(),
                )?;
                Ok(r)
            });
        match minted {
            Ok(r) => (serde_json::to_value(&r).ok(), None),
            Err(e) => {
                diagnostics.push(serde_json::json!({
                    "severity": "error",
                    "code": e.code,
                    "message": e.message,
                }));
                let mut p = SandboxRunPayload {
                    ok: false,
                    exit_code: 1,
                    stdout: joined_stdout,
                    observations,
                    obligations,
                    tests_passed,
                    engines_verified,
                    diagnostics,
                    receipt: None,
                    receipt_path: None,
                    ccr: None,
                    format,
                    wire_human: None,
                    sdsl_base64: None,
                };
                p.attach_dual_render();
                return p;
            }
        }
    } else {
        // Optional inline receipt if an existing external key is already present
        // (never auto-creates keys and never fails when no key exists).
        let inline = receipt::resolve_key_path(None)
            .ok()
            .filter(|(p, _)| {
                p.is_file()
                    && receipt::enforce_external_key_boundary_with_extra_root(
                        p,
                        Some(&source_path),
                        cwd.as_deref(),
                    )
                    .is_ok()
            })
            .and_then(|_| receipt::sign_receipt_in_memory(&receipt_input, None, false).ok())
            .and_then(|mut r| {
                receipt::bind_runtime_outputs_and_resign(
                    &mut r,
                    &joined_stdout,
                    &observations,
                    None,
                    cwd.as_deref(),
                )
                .ok()?;
                serde_json::to_value(&r).ok()
            });
        (inline, None)
    };

    // Auto-CCR: spill oversized stdout verbatim to `~/.ilo/ccr/<sha256>.out`
    // while keeping full `joined_stdout` cryptographically bound in receipt.stdout_sha256.
    let (inline_stdout, ccr_obj) = maybe_spill_ccr(&joined_stdout, max_inline_tokens);

    let mut payload = SandboxRunPayload {
        ok: true,
        exit_code: 0,
        stdout: inline_stdout,
        observations,
        obligations,
        tests_passed,
        engines_verified,
        diagnostics,
        receipt: signed_receipt,
        receipt_path: out_receipt_path,
        ccr: ccr_obj,
        format,
        wire_human: None,
        sdsl_base64: None,
    };
    payload.attach_dual_render();
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_schema_exposes_all_required_parameters() {
        let schema = tool_schema();
        assert_eq!(schema["name"], "ilo_sandbox_run");
        let props = schema["inputSchema"]["properties"].as_object().unwrap();
        for key in [
            "code",
            "strict",
            "cross_engine",
            "allow_fs",
            "allow_env",
            "allow_http",
            "allow_net",
            "allow_io",
            "max_steps",
            "receipt_path",
            "key_path",
        ] {
            assert!(props.contains_key(key), "missing schema property: {key}");
        }
        assert_eq!(props["strict"]["default"], true);
        assert_eq!(props["cross_engine"]["default"], false);
        assert_eq!(props["max_steps"]["default"], 100000);
        assert_eq!(
            schema["inputSchema"]["required"],
            serde_json::json!(["code"])
        );
    }

    #[test]
    fn parse_stderr_normalizes_runtime_guard_json_and_plain_errors() {
        let stderr = "{\"error\":{\"code\":\"ILO-R018\",\"message\":\"step cap\",\"hint\":\"raise it\"}}\nerror[ILO-R701]: bad key\n";
        let diags = parse_stderr_diagnostics(stderr);
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0]["code"], "ILO-R018");
        assert_eq!(diags[1]["code"], "ILO-R701");
    }
}
