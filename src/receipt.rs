//! External-key HMAC receipts for verified `ilo` artifacts (Zero v0.13.0 pattern).
//!
//! Trust boundary:
//! - Keys MUST live outside the target project / git repository directory
//!   (`--key <path>`, `$ILO_RECEIPT_KEY`, or `~/.ilo/receipt.key` with `0600` perms).
//! - Any key path resolving inside the target source file's directory or an
//!   enclosing git repository root is refused fail-closed with `ILO-R701`.
//! - Keys are never printed, logged, or embedded in `receipt.json`.
//! - Receipts bind `schema_version`, `ilo_version`, `source_path`, `source_sha256`,
//!   `artefact_sha256`, `tests_passed`, `tests_digest`, `policy_digest`,
//!   `strict_mode`, `engines_verified` (when present), and `timestamp_utc` under
//!   HMAC-SHA256 over canonical key-sorted JSON, verified in constant time via
//!   `subtle::ConstantTimeEq`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::ast;
use crate::caps::Caps;
use crate::lexer;
use crate::parser;

type HmacSha256 = Hmac<Sha256>;

pub const RECEIPT_SCHEMA_VERSION: u32 = 1;

/// Structured receipt error with stable diagnostic code (`ILO-R701` / `ILO-R702`).
#[derive(Debug, Clone)]
pub struct ReceiptError {
    pub code: &'static str,
    pub message: String,
}

impl ReceiptError {
    pub fn key_in_project(msg: impl Into<String>) -> Self {
        Self {
            code: "ILO-R701",
            message: msg.into(),
        }
    }

    pub fn verify_failed(msg: impl Into<String>) -> Self {
        Self {
            code: "ILO-R702",
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for ReceiptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for ReceiptError {}

/// Signed verification receipt written by `ilo check --receipt <path>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub schema_version: u32,
    pub ilo_version: String,
    pub source_path: String,
    pub source_sha256: String,
    pub artefact_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imports_digest: Option<String>,
    pub tests_passed: usize,
    pub tests_digest: String,
    pub policy_digest: String,
    pub strict_mode: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines_verified: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observations_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def_sig_hashes: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_effects: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timestamp_utc: String,
    pub hmac_sha256: String,
}

/// Optional Verified Code Mode execution metadata bound into a run receipt.
#[derive(Debug, Clone, Default)]
pub struct RunReceiptExtras {
    pub def_sig_hashes: Option<BTreeMap<String, String>>,
    pub declared_effects: Option<Vec<String>>,
    pub tool_calls_count: Option<u64>,
    pub tool_calls_digest: Option<String>,
    pub verdict: Option<String>,
    pub exit_code: Option<i32>,
    pub stdout_sha256: Option<String>,
}

/// Inputs collected during a passing `ilo check` run to mint a signed receipt.
pub struct ReceiptInput<'a> {
    pub source_path: &'a Path,
    pub source_bytes: &'a [u8],
    pub program: &'a ast::Program,
    pub tests_passed: usize,
    pub test_transcript: &'a [Value],
    pub caps: &'a Caps,
    pub max_steps: u64,
    pub strict_mode: bool,
    pub engines_verified: &'a [String],
}

/// Deterministic canonical JSON encoder (recursively sorts all object keys).
pub fn canonical_json_bytes(val: &Value) -> Vec<u8> {
    fn write_canon(v: &Value, out: &mut Vec<u8>) {
        match v {
            Value::Object(map) => {
                let sorted: BTreeMap<&String, &Value> = map.iter().collect();
                out.push(b'{');
                for (i, (k, val)) in sorted.into_iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    let ks = serde_json::to_string(k).expect("string serialization infallible");
                    out.extend_from_slice(ks.as_bytes());
                    out.push(b':');
                    write_canon(val, out);
                }
                out.push(b'}');
            }
            Value::Array(arr) => {
                out.push(b'[');
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    write_canon(item, out);
                }
                out.push(b']');
            }
            other => {
                let s = serde_json::to_string(other).expect("scalar serialization infallible");
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
    let mut buf = Vec::new();
    write_canon(val, &mut buf);
    buf
}

/// Lowercase hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn parse_source_for_receipt(path: &Path, source_str: &str) -> Result<ast::Program, ReceiptError> {
    let mut program = if path.extension().and_then(|e| e.to_str()) == Some("iloc") {
        crate::clear::parse_clear(source_str).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "target ilo-clear source '{}' failed to parse during receipt hashing: {e}",
                path.display()
            ))
        })?
    } else {
        let tokens = lexer::lex(source_str).map_err(|e| {
            ReceiptError::verify_failed(format!("failed to lex target source: {e}"))
        })?;
        let token_spans: Vec<(lexer::Token, ast::Span)> = tokens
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
        let (program, parse_errors) = parser::parse(token_spans);
        if !parse_errors.is_empty() {
            return Err(ReceiptError::verify_failed(
                "target source failed to parse during receipt artefact hashing".to_string(),
            ));
        }
        program
    };
    ast::resolve_aliases(&mut program);
    ast::desugar_dot_var_index(&mut program);
    Ok(program)
}

/// Compute canonical SHA-256 of the parsed+desugared AST artefact directly from source.
pub fn compute_artefact_sha256_from_source(source_str: &str) -> Result<String, ReceiptError> {
    compute_artefact_sha256_from_source_for_path(Path::new("source.@"), source_str)
}

/// Compute canonical SHA-256 of the parsed+desugared AST artefact, supporting both `.@`/`.ilo` and `.iloc`.
pub fn compute_artefact_sha256_from_source_for_path(
    path: &Path,
    source_str: &str,
) -> Result<String, ReceiptError> {
    let program = parse_source_for_receipt(path, source_str)?;
    compute_artefact_sha256(&program)
}

/// Compute canonical SHA-256 of the parsed AST artefact.
pub fn compute_artefact_sha256(program: &ast::Program) -> Result<String, ReceiptError> {
    let ast_val = serde_json::to_value(program)
        .map_err(|e| ReceiptError::verify_failed(format!("failed to serialize AST: {e}")))?;
    Ok(sha256_hex(&canonical_json_bytes(&ast_val)))
}

/// Compute canonical SHA-256 of the active verification & sandbox policy.
pub fn compute_policy_digest(caps: &Caps, max_steps: u64, strict_mode: bool) -> String {
    let policy_val = serde_json::json!({
        "caps": caps.policy_json(),
        "max_steps": max_steps,
        "strict_mode": strict_mode,
    });
    sha256_hex(&canonical_json_bytes(&policy_val))
}

/// Compute canonical SHA-256 of shadow test declarations + execution transcript.
pub fn compute_tests_digest(program: &ast::Program, transcript: &[Value]) -> String {
    let test_decls: Vec<Value> = program
        .declarations
        .iter()
        .filter(|d| matches!(d, ast::Decl::Test { .. }))
        .filter_map(|d| serde_json::to_value(d).ok())
        .collect();
    let payload = serde_json::json!({
        "decls": test_decls,
        "transcript": transcript,
    });
    sha256_hex(&canonical_json_bytes(&payload))
}

/// Compute a deterministic SHA-256 digest over all transitively `use`-imported
/// `.@`/`.ilo` files referenced from `source_path`. Returns `Ok(None)` when the
/// source has no file imports (preserving exact compatibility with single-file
/// receipts). Fails closed if an imported file is missing or unreadable.
pub fn compute_transitive_imports_digest(
    source_path: &Path,
) -> Result<Option<String>, ReceiptError> {
    let mut visited = std::collections::BTreeSet::<PathBuf>::new();
    let mut entries = Vec::<(String, String)>::new();
    let root_canon = resolve_path_best_effort(source_path);
    let root_dir = root_canon
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    visited.insert(root_canon.clone());

    fn walk(
        file_path: &Path,
        root_dir: &Path,
        visited: &mut std::collections::BTreeSet<PathBuf>,
        entries: &mut Vec<(String, String)>,
    ) -> Result<(), ReceiptError> {
        let bytes = fs::read(file_path).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "cannot read source/import '{}' while hashing transitive imports: {e}",
                file_path.display()
            ))
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "imported file '{}' is not valid UTF-8: {e}",
                file_path.display()
            ))
        })?;
        let program = if file_path.extension().and_then(|e| e.to_str()) == Some("iloc") {
            crate::clear::parse_clear(text).map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "failed to parse '{}' while hashing transitive imports: {e}",
                    file_path.display()
                ))
            })?
        } else {
            let tokens = lexer::lex(text).map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "failed to lex '{}' while hashing transitive imports: {e}",
                    file_path.display()
                ))
            })?;
            let token_spans: Vec<(lexer::Token, ast::Span)> = tokens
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
            let (program, _) = parser::parse(token_spans);
            program
        };
        let base_dir = file_path.parent().unwrap_or_else(|| Path::new("."));
        for decl in &program.declarations {
            if let ast::Decl::Use {
                path: import_rel, ..
            } = decl
            {
                let candidate = {
                    let p = base_dir.join(import_rel);
                    if p.is_file() {
                        p
                    } else if p.extension().is_none() {
                        let with_at = p.with_extension("@");
                        if with_at.is_file() {
                            with_at
                        } else {
                            p.with_extension("ilo")
                        }
                    } else {
                        p
                    }
                };
                let canon = resolve_path_best_effort(&candidate);
                if visited.insert(canon.clone()) {
                    let imp_bytes = fs::read(&canon).map_err(|e| {
                        ReceiptError::verify_failed(format!(
                            "cannot read transitively imported module '{}': {e}",
                            canon.display()
                        ))
                    })?;
                    let label = canon
                        .strip_prefix(root_dir)
                        .unwrap_or(&canon)
                        .to_string_lossy()
                        .into_owned();
                    entries.push((label, sha256_hex(&imp_bytes)));
                    walk(&canon, root_dir, visited, entries)?;
                }
            }
        }
        Ok(())
    }

    if source_path.is_file() {
        walk(&root_canon, &root_dir, &mut visited, &mut entries)?;
    }
    if entries.is_empty() {
        return Ok(None);
    }
    entries.sort();
    let payload = serde_json::json!(
        entries
            .into_iter()
            .map(|(p, h)| serde_json::json!({ "path": p, "sha256": h }))
            .collect::<Vec<_>>()
    );
    Ok(Some(sha256_hex(&canonical_json_bytes(&payload))))
}

/// Canonical payload JSON value excluding `hmac_sha256`.
///
/// Optional fields (`engines_verified`, `imports_digest`, `stdout_sha256`,
/// `observations_sha256`) are included whenever present/non-empty so every
/// recorded claim is bound into the HMAC-SHA256 signature while preserving
/// backward compatibility with legacy v26.9/v26.10 receipts.
fn payload_value(receipt: &Receipt) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(
        "artefact_sha256".into(),
        Value::from(receipt.artefact_sha256.clone()),
    );
    if !receipt.engines_verified.is_empty() {
        map.insert(
            "engines_verified".into(),
            serde_json::json!(receipt.engines_verified),
        );
    }
    map.insert(
        "ilo_version".into(),
        Value::from(receipt.ilo_version.clone()),
    );
    if let Some(ref imp) = receipt.imports_digest {
        map.insert("imports_digest".into(), Value::from(imp.clone()));
    }
    if let Some(ref obs) = receipt.observations_sha256 {
        map.insert("observations_sha256".into(), Value::from(obs.clone()));
    }
    map.insert(
        "policy_digest".into(),
        Value::from(receipt.policy_digest.clone()),
    );
    map.insert("schema_version".into(), Value::from(receipt.schema_version));
    map.insert(
        "source_path".into(),
        Value::from(receipt.source_path.clone()),
    );
    map.insert(
        "source_sha256".into(),
        Value::from(receipt.source_sha256.clone()),
    );
    if let Some(ref out) = receipt.stdout_sha256 {
        map.insert("stdout_sha256".into(), Value::from(out.clone()));
    }
    if let Some(ref hashes) = receipt.def_sig_hashes {
        map.insert("def_sig_hashes".into(), serde_json::json!(hashes));
    }
    if let Some(ref effects) = receipt.declared_effects {
        map.insert("declared_effects".into(), serde_json::json!(effects));
    }
    if let Some(count) = receipt.tool_calls_count {
        map.insert("tool_calls_count".into(), Value::from(count));
    }
    if let Some(ref digest) = receipt.tool_calls_digest {
        map.insert("tool_calls_digest".into(), Value::from(digest.clone()));
    }
    if let Some(ref verdict) = receipt.verdict {
        map.insert("verdict".into(), Value::from(verdict.clone()));
    }
    if let Some(exit_code) = receipt.exit_code {
        map.insert("exit_code".into(), Value::from(exit_code));
    }
    map.insert("strict_mode".into(), Value::from(receipt.strict_mode));
    map.insert(
        "tests_digest".into(),
        Value::from(receipt.tests_digest.clone()),
    );
    map.insert("tests_passed".into(), Value::from(receipt.tests_passed));
    map.insert(
        "timestamp_utc".into(),
        Value::from(receipt.timestamp_utc.clone()),
    );
    Value::Object(map)
}

/// Compute HMAC-SHA256 (lowercase hex) over canonical sorted JSON of payload fields.
fn compute_hmac(key_bytes: &[u8], payload: &Value) -> Result<String, ReceiptError> {
    let canon = canonical_json_bytes(payload);
    let mut mac = HmacSha256::new_from_slice(key_bytes)
        .map_err(|e| ReceiptError::verify_failed(format!("HMAC key initialization failed: {e}")))?;
    mac.update(&canon);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

// ── Path normalization & trust boundary enforcement (ILO-R701) ────────────────

/// Normalize a path even if its final component(s) do not exist yet:
/// canonicalize the deepest existing ancestor (resolving symlinks such as
/// `/var` -> `/private/var` on macOS), then lexically append remaining segments.
fn resolve_path_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    // Walk up until we find an existing ancestor to canonicalize, collecting tail segments.
    let mut cur = abs.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !cur.exists() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cur.parent() {
            Some(p) if p != cur => cur = p,
            _ => break,
        }
    }
    let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    // Clean any remaining `.` / `..` components lexically.
    let mut clean = PathBuf::new();
    for comp in base.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other.as_os_str()),
        }
    }
    clean
}

/// Walk upward from `start` looking for a `.git` entry (directory or worktree file).
fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut cur = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    loop {
        if cur.join(".git").exists() {
            return Some(resolve_path_best_effort(cur));
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => return None,
        }
    }
}

/// Resolve key path precedence: `--key` > `$ILO_RECEIPT_KEY` > `~/.ilo/receipt.key`.
/// Returns `(resolved_path, is_default_home_key)`.
pub fn resolve_key_path(explicit_key: Option<&Path>) -> Result<(PathBuf, bool), ReceiptError> {
    if let Some(p) = explicit_key {
        return Ok((p.to_path_buf(), false));
    }
    if let Ok(env_path) = std::env::var("ILO_RECEIPT_KEY") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return Ok((PathBuf::from(trimmed), false));
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .map_err(|_| {
            ReceiptError::verify_failed(
                "cannot locate default receipt key: neither --key, $ILO_RECEIPT_KEY, nor $HOME is set",
            )
        })?;
    Ok((PathBuf::from(home).join(".ilo").join("receipt.key"), true))
}

/// Enforce the Zero v0.13.0 trust boundary: refuse fail-closed (`ILO-R701`) if
/// `key_path` resides inside the target source file's directory, its git repo
/// root, or the current working directory's git repo root.
pub fn enforce_external_key_boundary(
    key_path: &Path,
    target_source: Option<&Path>,
) -> Result<(), ReceiptError> {
    enforce_external_key_boundary_with_extra_root(key_path, target_source, None)
}

/// Same as [`enforce_external_key_boundary`], with an optional additional
/// forbidden workspace root (used by `ilo_sandbox_run` to refuse keys inside
/// the caller's working directory even when it is not a git repository).
pub fn enforce_external_key_boundary_with_extra_root(
    key_path: &Path,
    target_source: Option<&Path>,
    extra_forbidden_root: Option<&Path>,
) -> Result<(), ReceiptError> {
    let key_norm = resolve_path_best_effort(key_path);

    let mut forbidden_roots: Vec<(&str, PathBuf)> = Vec::new();
    if let Some(src) = target_source {
        let src_norm = resolve_path_best_effort(src);
        if let Some(src_dir) = src_norm.parent() {
            forbidden_roots.push(("target source directory", src_dir.to_path_buf()));
            if let Some(git_root) = find_git_root(src_dir) {
                forbidden_roots.push(("target git repository root", git_root));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd_norm = resolve_path_best_effort(&cwd);
        if let Some(git_root) = find_git_root(&cwd_norm) {
            forbidden_roots.push(("current git repository root", git_root));
        }
    }
    if let Some(extra) = extra_forbidden_root {
        let extra_norm = resolve_path_best_effort(extra);
        let temp_norm = resolve_path_best_effort(&std::env::temp_dir());
        if extra_norm.parent().is_some() && extra_norm != temp_norm {
            forbidden_roots.push(("workspace directory", extra_norm));
        }
    }

    for (label, root) in forbidden_roots {
        if key_norm.starts_with(&root) {
            return Err(ReceiptError::key_in_project(format!(
                "refusing in-project receipt key '{}' (inside {}: '{}'); store receipt keys outside the project directory (e.g. ~/.ilo/receipt.key or $ILO_RECEIPT_KEY)",
                key_norm.display(),
                label,
                root.display()
            )));
        }
    }
    Ok(())
}

/// Read (or, when signing with default `~/.ilo/receipt.key`, auto-generate with
/// `0600` permissions) the HMAC key bytes after enforcing the external-key boundary.
fn load_key_bytes(
    explicit_key: Option<&Path>,
    target_source: Option<&Path>,
    allow_autogen_default: bool,
) -> Result<Vec<u8>, ReceiptError> {
    let (key_path, is_default) = resolve_key_path(explicit_key)?;
    enforce_external_key_boundary(&key_path, target_source)?;

    if !key_path.exists() {
        if allow_autogen_default && is_default {
            return create_default_key(&key_path);
        }
        return Err(ReceiptError::verify_failed(format!(
            "receipt key file not found: '{}'",
            key_path.display()
        )));
    }

    let raw = fs::read_to_string(&key_path).map_err(|e| {
        ReceiptError::verify_failed(format!(
            "cannot read receipt key '{}': {e}",
            key_path.display()
        ))
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ReceiptError::verify_failed(
            "receipt key file is empty".to_string(),
        ));
    }
    // Decode 64-char hex key (32 random bytes) when valid hex; otherwise accept
    // arbitrary non-empty secret bytes of >= 16 bytes.
    if let Ok(decoded) = hex::decode(trimmed)
        && decoded.len() >= 16
    {
        return Ok(decoded);
    }
    let bytes = trimmed.as_bytes().to_vec();
    if bytes.len() < 16 {
        return Err(ReceiptError::verify_failed(
            "receipt key must be at least 16 bytes (32 random bytes hex-encoded recommended)"
                .to_string(),
        ));
    }
    Ok(bytes)
}

/// Auto-generate 32 cryptographically random bytes at `~/.ilo/receipt.key` with
/// `0600` permissions (`0700` on parent `~/.ilo` directory on Unix).
fn create_default_key(key_path: &Path) -> Result<Vec<u8>, ReceiptError> {
    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "cannot create key directory '{}': {e}",
                parent.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let mut raw_bytes = [0u8; 32];
    getrandom::getrandom(&mut raw_bytes).map_err(|e| {
        ReceiptError::verify_failed(format!("failed to generate random receipt key: {e}"))
    })?;
    let hex_key = hex::encode(raw_bytes);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(key_path)
            .map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "cannot create receipt key '{}': {e}",
                    key_path.display()
                ))
            })?;
        f.write_all(format!("{hex_key}\n").as_bytes())
            .map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "cannot write receipt key '{}': {e}",
                    key_path.display()
                ))
            })?;
    }
    #[cfg(not(unix))]
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(key_path)
            .map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "cannot create receipt key '{}': {e}",
                    key_path.display()
                ))
            })?;
        f.write_all(format!("{hex_key}\n").as_bytes())
            .map_err(|e| {
                ReceiptError::verify_failed(format!(
                    "cannot write receipt key '{}': {e}",
                    key_path.display()
                ))
            })?;
    }

    Ok(raw_bytes.to_vec())
}

// ── Sign & Verify API ─────────────────────────────────────────────────────────

/// Sign a verification receipt in memory without writing it to disk.
pub fn sign_receipt_in_memory(
    input: &ReceiptInput<'_>,
    explicit_key: Option<&Path>,
    allow_autogen_default: bool,
) -> Result<Receipt, ReceiptError> {
    let key_bytes = load_key_bytes(explicit_key, Some(input.source_path), allow_autogen_default)?;

    let source_sha256 = sha256_hex(input.source_bytes);
    let source_str = std::str::from_utf8(input.source_bytes)
        .map_err(|e| ReceiptError::verify_failed(format!("source file is not valid UTF-8: {e}")))?;
    let artefact_sha256 =
        compute_artefact_sha256_from_source_for_path(input.source_path, source_str)?;
    let imports_digest = compute_transitive_imports_digest(input.source_path)?;
    let tests_digest = compute_tests_digest(input.program, input.test_transcript);
    let policy_digest = compute_policy_digest(input.caps, input.max_steps, input.strict_mode);
    let timestamp_utc = chrono::Utc::now().to_rfc3339();

    let mut receipt = Receipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        ilo_version: env!("CARGO_PKG_VERSION").to_string(),
        source_path: input.source_path.to_string_lossy().into_owned(),
        source_sha256,
        artefact_sha256,
        imports_digest,
        tests_passed: input.tests_passed,
        tests_digest,
        policy_digest,
        strict_mode: input.strict_mode,
        engines_verified: input.engines_verified.to_vec(),
        stdout_sha256: None,
        observations_sha256: None,
        def_sig_hashes: None,
        declared_effects: None,
        tool_calls_count: None,
        tool_calls_digest: None,
        verdict: None,
        exit_code: None,
        timestamp_utc,
        hmac_sha256: String::new(),
    };

    let payload = payload_value(&receipt);
    receipt.hmac_sha256 = compute_hmac(&key_bytes, &payload)?;
    Ok(receipt)
}

/// Sign and write a Verified Code Mode execution receipt from `ilo run --receipt`.
pub fn sign_and_write_run_receipt(
    input: &ReceiptInput<'_>,
    extras: &RunReceiptExtras,
    receipt_out_path: &Path,
    explicit_key: Option<&Path>,
) -> Result<Receipt, ReceiptError> {
    let key_bytes = load_key_bytes(explicit_key, Some(input.source_path), true)?;
    let source_sha256 = sha256_hex(input.source_bytes);
    let source_str = std::str::from_utf8(input.source_bytes)
        .map_err(|e| ReceiptError::verify_failed(format!("source file is not valid UTF-8: {e}")))?;
    let artefact_sha256 =
        compute_artefact_sha256_from_source_for_path(input.source_path, source_str)?;
    let imports_digest = compute_transitive_imports_digest(input.source_path)?;
    let tests_digest = compute_tests_digest(input.program, input.test_transcript);
    let policy_digest = compute_policy_digest(input.caps, input.max_steps, input.strict_mode);
    let timestamp_utc = chrono::Utc::now().to_rfc3339();

    let mut receipt = Receipt {
        schema_version: RECEIPT_SCHEMA_VERSION,
        ilo_version: env!("CARGO_PKG_VERSION").to_string(),
        source_path: input.source_path.to_string_lossy().into_owned(),
        source_sha256,
        artefact_sha256,
        imports_digest,
        tests_passed: input.tests_passed,
        tests_digest,
        policy_digest,
        strict_mode: input.strict_mode,
        engines_verified: input.engines_verified.to_vec(),
        stdout_sha256: extras.stdout_sha256.clone(),
        observations_sha256: None,
        def_sig_hashes: extras.def_sig_hashes.clone(),
        declared_effects: extras.declared_effects.clone(),
        tool_calls_count: extras.tool_calls_count,
        tool_calls_digest: extras.tool_calls_digest.clone(),
        verdict: extras.verdict.clone(),
        exit_code: extras.exit_code,
        timestamp_utc,
        hmac_sha256: String::new(),
    };
    let payload = payload_value(&receipt);
    receipt.hmac_sha256 = compute_hmac(&key_bytes, &payload)?;

    let pretty = serde_json::to_string_pretty(&receipt)
        .map_err(|e| ReceiptError::verify_failed(format!("failed to format receipt JSON: {e}")))?;
    if let Some(parent) = receipt_out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "cannot create receipt parent dir '{}': {e}",
                parent.display()
            ))
        })?;
    }
    fs::write(receipt_out_path, format!("{pretty}\n")).map_err(|e| {
        ReceiptError::verify_failed(format!(
            "cannot write receipt '{}': {e}",
            receipt_out_path.display()
        ))
    })?;
    Ok(receipt)
}

/// Bind Phase-2 runtime execution outputs (`stdout` + `#observe` JSON records)
/// into an already-minted receipt and re-sign it with the external HMAC key.
pub fn bind_runtime_outputs_and_resign(
    receipt: &mut Receipt,
    stdout: &str,
    observations: &[Value],
    explicit_key: Option<&Path>,
    extra_forbidden_root: Option<&Path>,
) -> Result<(), ReceiptError> {
    let (key_path, _is_default) = resolve_key_path(explicit_key)?;
    enforce_external_key_boundary_with_extra_root(
        &key_path,
        Some(Path::new(&receipt.source_path)),
        extra_forbidden_root,
    )?;
    let key_bytes = load_key_bytes(explicit_key, Some(Path::new(&receipt.source_path)), false)?;
    receipt.stdout_sha256 = Some(sha256_hex(stdout.as_bytes()));
    let obs_val = Value::Array(observations.to_vec());
    receipt.observations_sha256 = Some(sha256_hex(&canonical_json_bytes(&obs_val)));
    let payload = payload_value(receipt);
    receipt.hmac_sha256 = compute_hmac(&key_bytes, &payload)?;
    Ok(())
}

/// Sign and write a verification receipt for a passing `ilo check` run.
pub fn sign_and_write_receipt(
    input: &ReceiptInput<'_>,
    receipt_out_path: &Path,
    explicit_key: Option<&Path>,
) -> Result<Receipt, ReceiptError> {
    let receipt = sign_receipt_in_memory(input, explicit_key, true)?;

    let pretty = serde_json::to_string_pretty(&receipt)
        .map_err(|e| ReceiptError::verify_failed(format!("failed to format receipt JSON: {e}")))?;
    if let Some(parent) = receipt_out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            ReceiptError::verify_failed(format!(
                "cannot create receipt parent dir '{}': {e}",
                parent.display()
            ))
        })?;
    }
    fs::write(receipt_out_path, format!("{pretty}\n")).map_err(|e| {
        ReceiptError::verify_failed(format!(
            "cannot write receipt '{}': {e}",
            receipt_out_path.display()
        ))
    })?;
    Ok(receipt)
}

/// Verify an existing `receipt.json` against the external HMAC key AND the
/// target source file's current bytes & parsed AST artefact.
///
/// Fails closed on ANY mismatch:
/// - In-project key path (`ILO-R701`)
/// - Malformed JSON, unknown fields, empty `engines_verified`, or unsupported `schema_version` (`ILO-R702`)
/// - HMAC-SHA256 mismatch (constant-time compare) (`ILO-R702`)
/// - Missing or tampered source file (`source_sha256` mismatch) (`ILO-R702`)
/// - Parsed AST mismatch (`artefact_sha256` mismatch) (`ILO-R702`)
pub fn verify_receipt_file(
    receipt_path: &Path,
    file_override: Option<&Path>,
    explicit_key: Option<&Path>,
) -> Result<Receipt, ReceiptError> {
    let raw = fs::read_to_string(receipt_path).map_err(|e| {
        ReceiptError::verify_failed(format!(
            "cannot read receipt '{}': {e}",
            receipt_path.display()
        ))
    })?;
    let raw_val: Value = serde_json::from_str(&raw)
        .map_err(|e| ReceiptError::verify_failed(format!("invalid receipt JSON: {e}")))?;
    if let Some(ev) = raw_val.get("engines_verified")
        && ev.as_array().is_some_and(|a| a.is_empty())
    {
        return Err(ReceiptError::verify_failed(
            "receipt field 'engines_verified' cannot be empty".to_string(),
        ));
    }
    let receipt: Receipt = serde_json::from_value(raw_val)
        .map_err(|e| ReceiptError::verify_failed(format!("invalid receipt JSON: {e}")))?;

    if receipt.schema_version != 1 && receipt.schema_version != 2 {
        return Err(ReceiptError::verify_failed(format!(
            "unsupported receipt schema_version {} (expected 1 or 2)",
            receipt.schema_version
        )));
    }

    let source_path = match file_override {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(&receipt.source_path),
    };

    // Enforce trust boundary against target source directory and git repo roots.
    let key_bytes = load_key_bytes(explicit_key, Some(&source_path), false)?;

    // Constant-time HMAC verification over canonical payload.
    let expected_hmac = compute_hmac(&key_bytes, &payload_value(&receipt))?;
    let expected_bytes = expected_hmac.as_bytes();
    let actual_bytes = receipt.hmac_sha256.as_bytes();
    let mac_ok = expected_bytes.len() == actual_bytes.len()
        && bool::from(expected_bytes.ct_eq(actual_bytes));
    if !mac_ok {
        return Err(ReceiptError::verify_failed(
            "receipt HMAC-SHA256 verification failed (receipt tampered or wrong key)".to_string(),
        ));
    }

    // Re-hash source file bytes.
    let source_bytes = fs::read(&source_path).map_err(|e| {
        ReceiptError::verify_failed(format!(
            "cannot read target source file '{}': {e}",
            source_path.display()
        ))
    })?;
    let actual_source_sha = sha256_hex(&source_bytes);
    if actual_source_sha != receipt.source_sha256 {
        return Err(ReceiptError::verify_failed(format!(
            "source_sha256 mismatch for '{}' (expected {}, got {})",
            source_path.display(),
            receipt.source_sha256,
            actual_source_sha
        )));
    }

    // Re-parse source and verify AST artefact digest.
    let source_str = std::str::from_utf8(&source_bytes).map_err(|e| {
        ReceiptError::verify_failed(format!("target source file is not valid UTF-8: {e}"))
    })?;
    let actual_artefact_sha =
        compute_artefact_sha256_from_source_for_path(&source_path, source_str)?;
    if actual_artefact_sha != receipt.artefact_sha256 {
        return Err(ReceiptError::verify_failed(format!(
            "artefact_sha256 mismatch (expected {}, got {})",
            receipt.artefact_sha256, actual_artefact_sha
        )));
    }

    // Re-hash transitive `use`-imported modules and fail closed on any change.
    let actual_imports = compute_transitive_imports_digest(&source_path)?;
    if actual_imports != receipt.imports_digest {
        return Err(ReceiptError::verify_failed(format!(
            "imports_digest mismatch for '{}' (expected {:?}, got {:?})",
            source_path.display(),
            receipt.imports_digest,
            actual_imports
        )));
    }

    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn canonical_json_sorts_keys_recursively() {
        let a = serde_json::json!({"z": 1, "a": {"d": true, "b": [2, 1]}});
        let b = serde_json::json!({"a": {"b": [2, 1], "d": true}, "z": 1});
        assert_eq!(canonical_json_bytes(&a), canonical_json_bytes(&b));
        assert_eq!(
            String::from_utf8(canonical_json_bytes(&a)).unwrap(),
            r#"{"a":{"b":[2,1],"d":true},"z":1}"#
        );
    }

    #[test]
    fn external_key_boundary_refuses_in_project_key() {
        let proj = TempDir::new().unwrap();
        let src = proj.path().join("app.@");
        fs::write(&src, "main>n;1\n").unwrap();
        let bad_key = proj.path().join("receipt.key");
        fs::write(&bad_key, "a".repeat(32)).unwrap();

        let err = enforce_external_key_boundary(&bad_key, Some(&src)).unwrap_err();
        assert_eq!(err.code, "ILO-R701");
    }

    #[test]
    fn external_key_boundary_allows_key_outside_project() {
        let proj = TempDir::new().unwrap();
        let key_dir = TempDir::new().unwrap();
        let src = proj.path().join("app.@");
        fs::write(&src, "main>n;1\n").unwrap();
        let ok_key = key_dir.path().join("receipt.key");
        fs::write(&ok_key, "a".repeat(32)).unwrap();

        assert!(enforce_external_key_boundary(&ok_key, Some(&src)).is_ok());
    }

    #[test]
    fn engines_verified_is_bound_in_hmac_and_legacy_v26_9_receipt_verifies() {
        let proj = TempDir::new().unwrap();
        let key_dir = TempDir::new().unwrap();
        let src = proj.path().join("app.@");
        let src_text = "add a:n b:n>n;+a b\n";
        fs::write(&src, src_text).unwrap();
        let key_path = key_dir.path().join("ext.key");
        fs::write(&key_path, "a".repeat(32)).unwrap();

        let tokens = lexer::lex(src_text).unwrap();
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
        let (mut prog, errs) = parser::parse(spans);
        assert!(errs.is_empty());
        ast::resolve_aliases(&mut prog);
        ast::desugar_dot_var_index(&mut prog);

        let caps = Caps::Permissive;
        let engines = vec!["interp".to_string(), "vm".to_string()];
        let receipt_path = proj.path().join("receipt.json");
        let input = ReceiptInput {
            source_path: &src,
            source_bytes: src_text.as_bytes(),
            program: &prog,
            tests_passed: 1,
            test_transcript: &[],
            caps: &caps,
            max_steps: 0,
            strict_mode: true,
            engines_verified: &engines,
        };
        let signed = sign_and_write_receipt(&input, &receipt_path, Some(&key_path)).unwrap();
        assert_eq!(signed.engines_verified, engines);
        assert!(verify_receipt_file(&receipt_path, None, Some(&key_path)).is_ok());

        // Tampering engines_verified fails closed with ILO-R702.
        let mut tampered: Value =
            serde_json::from_str(&fs::read_to_string(&receipt_path).unwrap()).unwrap();
        tampered["engines_verified"] = serde_json::json!(["interp", "vm", "jit"]);
        fs::write(
            &receipt_path,
            serde_json::to_string_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err = verify_receipt_file(&receipt_path, None, Some(&key_path)).unwrap_err();
        assert_eq!(err.code, "ILO-R702");

        // Legacy v26.9 receipt (without engines_verified field) still verifies cleanly.
        let legacy_path = proj.path().join("legacy_receipt.json");
        let empty_engines: Vec<String> = Vec::new();
        let legacy_input = ReceiptInput {
            engines_verified: &empty_engines,
            ..input
        };
        sign_and_write_receipt(&legacy_input, &legacy_path, Some(&key_path)).unwrap();
        let legacy_raw = fs::read_to_string(&legacy_path).unwrap();
        assert!(!legacy_raw.contains("engines_verified"));
        assert!(verify_receipt_file(&legacy_path, None, Some(&key_path)).is_ok());

        // Injecting empty engines_verified into legacy receipt fails closed.
        let mut bad_legacy: Value = serde_json::from_str(&legacy_raw).unwrap();
        bad_legacy["engines_verified"] = serde_json::json!([]);
        fs::write(
            &legacy_path,
            serde_json::to_string_pretty(&bad_legacy).unwrap(),
        )
        .unwrap();
        let err2 = verify_receipt_file(&legacy_path, None, Some(&key_path)).unwrap_err();
        assert_eq!(err2.code, "ILO-R702");
    }
}
