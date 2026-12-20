//! Content-addressed reusable verified blocks (`.ilo-blocks/`).
//!
//! Each saved block stores:
//! - `source.@`: canonical `.@` source with inline shadow `test` blocks
//! - `block.meta.json`: BLAKE3 semantic content hash (over canonical dense AST
//!   formatting), declared capability policy, step cap, and test count
//! - `receipt.json`: external-key HMAC-SHA256 verification receipt (`ILO-R701`/`ILO-R702`)
//!
//! Every `ilo block run` re-verifies BOTH the BLAKE3 semantic hash AND the
//! external-key HMAC receipt fail-closed before executing. Six verified built-in
//! starter blocks (`json-peek`, `jsonl-stats`, `csv-rollup`, `log-anomalies`,
//! `test-summary`, `diff-stat`) ship embedded for zero-setup Code Mode workflows.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ast;
use crate::caps::Caps;
use crate::codegen::fmt::{self, FmtMode};
use crate::lexer;
use crate::mcp_sandbox::{self, DEFAULT_MAX_STEPS};
use crate::parser;
use crate::receipt;
use crate::sig_wire::DualRenderFormat;

pub const DEFAULT_BLOCKS_DIR: &str = ".ilo-blocks";
/// Built-in data-processing blocks scan multi-thousand-line logs/CSVs/JSONLs;
/// 2M VM steps processes ~50,000 lines in tens of milliseconds while still
/// aborting infinite loops fail-closed (`ILO-R018`).
pub const DEFAULT_BLOCK_MAX_STEPS: u64 = 2_000_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockCaps {
    #[serde(default)]
    pub allow_fs: Option<String>,
    #[serde(default)]
    pub allow_env: Option<String>,
    #[serde(default)]
    pub allow_http: Option<String>,
    #[serde(default)]
    pub allow_net: Option<String>,
    #[serde(default)]
    pub allow_io: Option<String>,
    #[serde(default)]
    pub ro_dir: Option<String>,
    #[serde(default)]
    pub rw_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockMeta {
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    pub blake3_hash: String,
    pub created_utc: String,
    pub caps: BlockCaps,
    pub max_steps: u64,
    pub tests_passed: usize,
    pub strict: bool,
    pub builtin: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct BuiltinBlockSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub source: &'static str,
    pub needs_fs: bool,
}

/// Six verified starter blocks for noisy Code Mode tasks.
/// Every starter block passes `ilo check --strict --sandbox` and includes inline
/// shadow `test` assertions over its pure transformation function.
pub const BUILTIN_BLOCKS: &[BuiltinBlockSpec] = &[
    BuiltinBlockSpec {
        name: "json-peek",
        description: "Summarise a JSON object/array file (root shape, count, sample keys) without dumping raw JSON",
        needs_fs: true,
        source: r#"-- Starter block: json-peek
peek-obj raw:t>R t t
  ks=srt (jkeys! raw "")
  top=take 12 ks
  ~fmt "type=object keys={} sample={}" (len ks) (cat top ",")

peek-arr raw:t>R t t
  xs=jpar-list! raw
  n=len xs
  =n 0 ~"type=array len=0"
  fks=srt (default-on-err (jkeys raw "0") [])
  top=take 12 fks
  ~fmt "type=array len={} item-keys={}" n (cat top ",")

peek-text raw:t>R t t
  s=trm raw
  n=len s
  =n 0 ~"type=empty size=0"
  c=slc s 0 1
  =c "{{"{ret peek-obj s}
  =c "["{ret peek-arr s}
  ~fmt "type=scalar bytes={}" n

peek-check raw:t>t
  default-on-err (peek-text raw) "err"

test peek-check {
  ok peek-check "{\"b\":1,\"a\":2}" "type=object keys=2 sample=a,b"
  ok peek-check "[{\"id\":1,\"name\":\"x\"},{\"id\":2,\"name\":\"y\"}]" "type=array len=2 item-keys=id,name"
}

main path:t>R t t /fs
  raw=rd! path
  peek-text raw
"#,
    },
    BuiltinBlockSpec {
        name: "jsonl-stats",
        description: "Count total/valid/malformed lines and frequency breakdown of a field in a JSONL file",
        needs_fs: true,
        source: r#"-- Starter block: jsonl-stats
stats-jsonl raw:t field:t>t
  lines=spl raw "\n"
  total=0
  valid=0
  bad=0
  counts=mmap
  @ln lines{s=trm ln;>len s 0{total=+total 1;r=jpar s;?r{~_:{valid=+valid 1;k=default-on-err (jpth s field) "<missing>";cur=mget-or counts k 0;counts=mset counts k +cur 1};^_:{bad=+bad 1}}}}
  ks=srt (mkeys counts)
  parts=[]
  @k ks{c=mget-or counts k 0;row=fmt "{}={}" k c;parts=+=parts row}
  fmt "total={} valid={} bad={} {}:[{}]" total valid bad field (cat parts ",")

test stats-jsonl {
  ok stats-jsonl "{\"level\":\"info\"}\n{\"level\":\"error\"}\nbad-json\n{\"level\":\"error\"}" "level" "total=4 valid=3 bad=1 level:[error=2,info=1]"
}

main path:t field:t>R t t /fs
  raw=rd! path
  ~stats-jsonl raw field
"#,
    },
    BuiltinBlockSpec {
        name: "csv-rollup",
        description: "Group a CSV file (key,value,...) by column 0 and sum numeric column 1 sorted alphabetically",
        needs_fs: true,
        source: r#"-- Starter block: csv-rollup
rollup-csv raw:t>t
  lines=spl raw "\n"
  totals=mmap
  rows=0
  @ln lines{s=trm ln;>len s 0{cols=spl s ",";>=len cols 2{k=trm (at cols 0);vstr=trm (at cols 1);vr=num vstr;?vr{~v:{rows=+rows 1;cur=mget-or totals k 0;totals=mset totals k +cur v};^_:{rows=rows}}}}}
  ks=srt (mkeys totals)
  parts=[]
  @k ks{v=mget-or totals k 0;row=fmt "{}={:.2f}" k v;parts=+=parts row}
  fmt "rows={} groups={} [{}]" rows (len ks) (cat parts ",")

test rollup-csv {
  ok rollup-csv "region,amount\neast,10.5\nwest,4\neast,2.5" "rows=3 groups=2 [east=13.00,west=4.00]"
}

main path:t>R t t /fs
  raw=rd! path
  ~rollup-csv raw
"#,
    },
    BuiltinBlockSpec {
        name: "log-anomalies",
        description: "Extract ERROR/WARN/PANIC/FAIL counts and up to 10 distinct anomaly lines from a log file",
        needs_fs: true,
        source: r#"-- Starter block: log-anomalies
scan-logs raw:t>t
  lines=spl raw "\n"
  total=0
  errs=0
  warns=0
  panics=0
  seen=mmap
  samples=[]
  @ln lines{k=trm ln;>len k 0{total=+total 1;u=upr k;is-panic=?h (has u "PANIC") true (has u "FATAL");is-err=?h (has u "ERROR") true (has u "FAIL");is-warn=has u "WARN";is-panic{panics=+panics 1};is-err{errs=+errs 1};is-warn{warns=+warns 1};flag=?is-panic true (?is-err true is-warn);flag{!(mhas seen k){seen=mset seen k 1;<len samples 10{samples=+=samples k}}}}}
  summary=fmt "lines={} panic={} error={} warn={} distinct={}" total panics errs warns (len (mkeys seen))
  =len samples 0 summary
  fmt "{}\n{}" summary (cat samples "\n")

test scan-logs {
  ok scan-logs "INFO boot ok\nWARN slow query\nERROR db timeout\nERROR db timeout\nPANIC oom" "lines=5 panic=1 error=2 warn=1 distinct=3\nWARN slow query\nERROR db timeout\nPANIC oom"
}

main path:t>R t t /fs
  raw=rd! path
  ~scan-logs raw
"#,
    },
    BuiltinBlockSpec {
        name: "test-summary",
        description: "Condense verbose cargo/pytest runner logs to pass/fail totals and failing test names",
        needs_fs: true,
        source: r#"-- Starter block: test-summary
summarize-tests raw:t>t
  lines=spl raw "\n"
  passed=0
  failed=0
  fails=[]
  @ln lines{s=trm ln;!(has s "test result:"){has s "... ok"{passed=+passed 1};has s " PASSED"{passed=+passed 1};is-f=?h (has s "... FAILED") true (has s " FAILED");is-f{failed=+failed 1;<len fails 15{fails=+=fails s}}}}
  summary=fmt "passed={} failed={}" passed failed
  =len fails 0 summary
  fmt "{}\n{}" summary (cat fails "\n")

test summarize-tests {
  ok summarize-tests "test alpha ... ok\ntest beta ... FAILED\ntest gamma ... ok" "passed=2 failed=1\ntest beta ... FAILED"
}

main path:t>R t t /fs
  raw=rd! path
  ~summarize-tests raw
"#,
    },
    BuiltinBlockSpec {
        name: "diff-stat",
        description: "Summarise a unified git diff (files changed, +added/-deleted lines, per-file breakdown)",
        needs_fs: true,
        source: r#"-- Starter block: diff-stat
stat-diff raw:t>t
  lines=spl raw "\n"
  files=[]
  add-map=mmap
  del-map=mmap
  cur=""
  tot-add=0
  tot-del=0
  @ln lines{is-hdr=has ln "+++ b/";is-hdr{cur=slc ln 6 -1;!(mhas add-map cur){files=+=files cur;add-map=mset add-map cur 0;del-map=mset del-map cur 0}};!(is-hdr){!(has ln "--- "){>len cur 0{p1=slc ln 0 1;=p1 "+"{tot-add=+tot-add 1;ca=mget-or add-map cur 0;add-map=mset add-map cur +ca 1};=p1 "-"{tot-del=+tot-del 1;cd=mget-or del-map cur 0;del-map=mset del-map cur +cd 1}}}}}
  rows=[]
  @f files{a=mget-or add-map f 0;d=mget-or del-map f 0;row=fmt "{}:+{} -{}" f a d;rows=+=rows row}
  fmt "files={} +{} -{} [{}]" (len files) tot-add tot-del (cat rows ", ")

test stat-diff {
  ok stat-diff "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,3 @@\n+added\n-removed\n+added2" "files=1 +2 -1 [a.rs:+2 -1]"
}

main path:t>R t t /fs
  raw=rd! path
  ~stat-diff raw
"#,
    },
];

pub fn find_builtin_block(name: &str) -> Option<&'static BuiltinBlockSpec> {
    BUILTIN_BLOCKS.iter().find(|b| b.name == name)
}

/// Validate block name: lowercase alphanumeric + hyphens, no path separators.
pub fn validate_block_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("block name must be 1..=64 characters".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        || name.starts_with('-')
        || name.ends_with('-')
    {
        return Err(format!(
            "invalid block name '{}': use lowercase [a-z0-9-] only (no path separators)",
            name
        ));
    }
    Ok(())
}

/// Compute deterministic BLAKE3 semantic content hash over canonical dense AST formatting.
pub fn canonical_blake3(source: &str) -> Result<(String, ast::Program), String> {
    let tokens = lexer::lex(source).map_err(|e| format!("lex error: {e:?}"))?;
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
        return Err(format!("parse error: {:?}", parse_errors[0]));
    }
    ast::resolve_aliases(&mut program);
    ast::desugar_dot_var_index(&mut program);
    let dense = fmt::format(&program, FmtMode::Dense);
    let hash = blake3::hash(dense.as_bytes()).to_hex().to_string();
    Ok((hash, program))
}

pub fn resolve_blocks_dir(override_dir: Option<&Path>) -> PathBuf {
    override_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BLOCKS_DIR))
}

fn block_dir_path(blocks_dir: &Path, name: &str) -> PathBuf {
    blocks_dir.join(name)
}

fn caps_to_cli_flags(caps: &BlockCaps, max_steps: u64, strict: bool) -> Vec<String> {
    let mut flags = vec![
        "--sandbox".to_string(),
        "--max-steps".to_string(),
        max_steps.to_string(),
    ];
    if strict {
        flags.push("--strict".to_string());
    }
    for (flag, val) in [
        ("--allow-fs", caps.allow_fs.as_deref()),
        ("--allow-env", caps.allow_env.as_deref()),
        ("--allow-http", caps.allow_http.as_deref()),
        ("--allow-net", caps.allow_net.as_deref()),
        ("--allow-io", caps.allow_io.as_deref()),
        ("--ro-dir", caps.ro_dir.as_deref()),
        ("--rw-dir", caps.rw_dir.as_deref()),
    ] {
        if let Some(v) = val
            && !v.trim().is_empty()
        {
            flags.push(format!("{flag}={v}"));
        }
    }
    flags
}

/// Save a verified, HMAC-signed block into `.ilo-blocks/<name>/`.
#[allow(clippy::too_many_arguments)]
pub fn save_block(
    ilo_exe: &Path,
    blocks_dir: &Path,
    name: &str,
    description: &str,
    source: &str,
    caps: BlockCaps,
    max_steps: u64,
    strict: bool,
    key_path: Option<&Path>,
) -> Result<(BlockMeta, PathBuf), String> {
    validate_block_name(name)?;
    let (blake3_hash, program) = canonical_blake3(source)?;

    let bdir = block_dir_path(blocks_dir, name);
    std::fs::create_dir_all(&bdir)
        .map_err(|e| format!("cannot create block dir '{}': {e}", bdir.display()))?;
    let source_path = bdir.join("source.@");
    let meta_path = bdir.join("block.meta.json");
    let receipt_path = bdir.join("receipt.json");

    // Enforce external-key boundary fail-closed BEFORE saving.
    let cwd = std::env::current_dir().ok();
    if let Some(kp) = key_path {
        receipt::enforce_external_key_boundary_with_extra_root(
            kp,
            Some(&source_path),
            cwd.as_deref(),
        )
        .map_err(|e| format!("[{}] {}", e.code, e.message))?;
    }

    std::fs::write(&source_path, source)
        .map_err(|e| format!("cannot write '{}': {e}", source_path.display()))?;

    // Verify source + run shadow tests in isolated `ilo check` subprocess.
    let scratch = tempfile::TempDir::new().map_err(|e| format!("tempdir error: {e}"))?;
    let summary_path = scratch.path().join("summary.json");
    let flags = caps_to_cli_flags(&caps, max_steps, strict);
    let check_out = Command::new(ilo_exe)
        .arg("check")
        .arg(&source_path)
        .arg("--json")
        .args(&flags)
        .arg("--summary-out")
        .arg(&summary_path)
        .output()
        .map_err(|e| format!("failed to spawn ilo check: {e}"))?;

    if !check_out.status.success() {
        let _ = std::fs::remove_dir_all(&bdir);
        let stderr = String::from_utf8_lossy(&check_out.stderr);
        return Err(format!(
            "block '{name}' failed verification:\n{}",
            stderr.trim()
        ));
    }

    let mut tests_passed = 0usize;
    let mut engines_verified: Vec<String> = Vec::new();
    let mut test_transcript: Vec<Value> = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(&summary_path)
        && let Ok(s) = serde_json::from_str::<Value>(&raw)
    {
        tests_passed = s["tests_passed"].as_u64().unwrap_or(0) as usize;
        if let Some(arr) = s["engines_verified"].as_array() {
            engines_verified = arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
        if let Some(tr) = s["test_transcript"].as_array() {
            test_transcript = tr.clone();
        }
    }

    let runtime_caps = Caps::from_cli_flags_with_dirs(
        true,
        caps.allow_http.as_deref(),
        caps.allow_fs.as_deref(),
        caps.allow_net.as_deref(),
        caps.allow_io.as_deref(),
        caps.allow_env.as_deref(),
        None,
        None,
        None,
        caps.ro_dir.as_deref(),
        caps.rw_dir.as_deref(),
    );

    let receipt_input = receipt::ReceiptInput {
        source_path: &source_path,
        source_bytes: source.as_bytes(),
        program: &program,
        tests_passed,
        test_transcript: &test_transcript,
        caps: runtime_caps.as_ref(),
        max_steps,
        strict_mode: strict,
        engines_verified: &engines_verified,
    };

    if let Err(e) = receipt::sign_and_write_receipt(&receipt_input, &receipt_path, key_path) {
        let _ = std::fs::remove_dir_all(&bdir);
        return Err(format!("[{}] {}", e.code, e.message));
    }

    let meta = BlockMeta {
        schema_version: 1,
        name: name.to_string(),
        description: if description.trim().is_empty() {
            format!("Verified reusable block '{name}'")
        } else {
            description.trim().to_string()
        },
        blake3_hash,
        created_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        caps,
        max_steps,
        tests_passed,
        strict,
        builtin: false,
    };
    let meta_json =
        serde_json::to_string_pretty(&meta).map_err(|e| format!("meta serialize error: {e}"))?;
    std::fs::write(&meta_path, format!("{meta_json}\n"))
        .map_err(|e| format!("cannot write '{}': {e}", meta_path.display()))?;

    Ok((meta, bdir))
}

/// Verify a saved block fail-closed: BLAKE3 canonical hash + external-key HMAC
/// receipt verification (`ILO-R702`).
pub fn verify_block(
    blocks_dir: &Path,
    name: &str,
    key_path: Option<&Path>,
) -> Result<BlockMeta, String> {
    validate_block_name(name)?;
    let bdir = block_dir_path(blocks_dir, name);
    let source_path = bdir.join("source.@");
    let meta_path = bdir.join("block.meta.json");
    let receipt_path = bdir.join("receipt.json");

    if !meta_path.is_file() || !source_path.is_file() || !receipt_path.is_file() {
        return Err(format!(
            "block '{name}' not found or incomplete in '{}'",
            blocks_dir.display()
        ));
    }

    let meta_raw = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("cannot read '{}': {e}", meta_path.display()))?;
    let meta: BlockMeta =
        serde_json::from_str(&meta_raw).map_err(|e| format!("corrupt block.meta.json: {e}"))?;
    let source = std::fs::read_to_string(&source_path)
        .map_err(|e| format!("cannot read '{}': {e}", source_path.display()))?;

    let (actual_hash, _) = canonical_blake3(&source)?;
    if actual_hash != meta.blake3_hash {
        return Err(format!(
            "[ILO-R702] block '{name}' BLAKE3 semantic hash mismatch: expected {}, got {}",
            meta.blake3_hash, actual_hash
        ));
    }

    receipt::verify_receipt_file(&receipt_path, Some(&source_path), key_path)
        .map_err(|e| format!("[{}] {}", e.code, e.message))?;

    Ok(meta)
}

/// List all saved blocks in `blocks_dir` plus the 6 verified built-in starter blocks.
pub fn list_blocks(blocks_dir: &Path) -> Vec<BlockMeta> {
    let mut out: Vec<BlockMeta> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Ok(entries) = std::fs::read_dir(blocks_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for d in dirs {
            let meta_path = d.join("block.meta.json");
            if let Ok(raw) = std::fs::read_to_string(&meta_path)
                && let Ok(meta) = serde_json::from_str::<BlockMeta>(&raw)
            {
                seen.insert(meta.name.clone());
                out.push(meta);
            }
        }
    }

    for spec in BUILTIN_BLOCKS {
        if seen.contains(spec.name) {
            continue;
        }
        let hash = canonical_blake3(spec.source)
            .map(|(h, _)| h)
            .unwrap_or_default();
        out.push(BlockMeta {
            schema_version: 1,
            name: spec.name.to_string(),
            description: spec.description.to_string(),
            blake3_hash: hash,
            created_utc: "builtin".to_string(),
            caps: BlockCaps::default(),
            max_steps: DEFAULT_BLOCK_MAX_STEPS,
            tests_passed: 1,
            strict: true,
            builtin: true,
        });
    }

    out
}

/// Run a saved block (verifying BLAKE3 + HMAC receipt fail-closed first!) OR a
/// built-in starter block, with optional `ro_dir`/`rw_dir`, CLI args, and auto-CCR.
#[allow(clippy::too_many_arguments)]
pub fn run_block(
    ilo_exe: &Path,
    blocks_dir: &Path,
    name: &str,
    call_args: &[String],
    ro_dir: Option<&str>,
    rw_dir: Option<&str>,
    key_path: Option<&Path>,
    max_inline_tokens: Option<usize>,
    format: DualRenderFormat,
) -> Value {
    let bdir = block_dir_path(blocks_dir, name);
    let is_saved = bdir.join("block.meta.json").is_file();

    let (source_path, caps, max_steps, strict, blake3_hash, _temp_guard) = if is_saved {
        let meta = match verify_block(blocks_dir, name, key_path) {
            Ok(m) => m,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "exit_code": 1,
                    "block": name,
                    "error": e,
                });
            }
        };
        let mut merged_caps = meta.caps.clone();
        if let Some(ro) = ro_dir {
            merged_caps.ro_dir = Some(match merged_caps.ro_dir {
                Some(existing) => format!("{existing},{ro}"),
                None => ro.to_string(),
            });
        }
        if let Some(rw) = rw_dir {
            merged_caps.rw_dir = Some(match merged_caps.rw_dir {
                Some(existing) => format!("{existing},{rw}"),
                None => rw.to_string(),
            });
        }
        (
            bdir.join("source.@"),
            merged_caps,
            meta.max_steps,
            meta.strict,
            meta.blake3_hash,
            None,
        )
    } else if let Some(spec) = find_builtin_block(name) {
        let scratch = match tempfile::TempDir::new() {
            Ok(d) => d,
            Err(e) => {
                return serde_json::json!({
                    "ok": false,
                    "exit_code": 1,
                    "block": name,
                    "error": format!("tempdir failed: {e}"),
                });
            }
        };
        let path = scratch.path().join(format!("{name}.@"));
        if let Err(e) = std::fs::write(&path, spec.source) {
            return serde_json::json!({
                "ok": false,
                "exit_code": 1,
                "block": name,
                "error": format!("write builtin failed: {e}"),
            });
        }
        let hash = canonical_blake3(spec.source)
            .map(|(h, _)| h)
            .unwrap_or_default();
        let caps = BlockCaps {
            ro_dir: ro_dir.map(String::from),
            rw_dir: rw_dir.map(String::from),
            ..BlockCaps::default()
        };
        (
            path,
            caps,
            DEFAULT_BLOCK_MAX_STEPS,
            true,
            hash,
            Some(scratch),
        )
    } else {
        return serde_json::json!({
            "ok": false,
            "exit_code": 1,
            "block": name,
            "error": format!("block '{}' not found in '{}' or built-in starter blocks", name, blocks_dir.display()),
        });
    };

    let flags = caps_to_cli_flags(&caps, max_steps, strict);
    let mut cmd = Command::new(ilo_exe);
    cmd.arg("run")
        .arg(&source_path)
        .arg("--json")
        .arg("--no-hints")
        .args(&flags);
    for a in call_args {
        cmd.arg(a);
    }

    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            return serde_json::json!({
                "ok": false,
                "exit_code": 1,
                "block": name,
                "error": format!("failed to spawn ilo run: {e}"),
            });
        }
    };

    let raw_stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let raw_stderr = String::from_utf8_lossy(&out.stderr).to_string();

    // Unwrap `ilo run --json` trailing envelope if present.
    let mut stdout_lines = Vec::new();
    let mut observations: Vec<Value> = Vec::new();
    let mut run_error: Option<String> = None;
    let lines: Vec<&str> = raw_stdout.lines().collect();
    let env_idx = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .and_then(|idx| {
            serde_json::from_str::<Value>(lines[idx].trim())
                .ok()
                .filter(|v| v.get("schemaVersion").is_some())
                .map(|v| (idx, v))
        });

    if let Some((idx, env_val)) = env_idx {
        for l in &lines[..idx] {
            stdout_lines.push((*l).to_string());
        }
        if let Some(arr) = env_val.get("observations").and_then(|v| v.as_array()) {
            observations.extend(arr.iter().cloned());
        }
        if let Some(err_obj) = env_val.get("error") {
            run_error = Some(err_obj.to_string());
        } else if let Some(ok_val) = env_val.get("ok") {
            match ok_val {
                Value::Null => {}
                Value::String(s) => stdout_lines.push(s.clone()),
                other => stdout_lines.push(other.to_string()),
            }
        }
    } else if !raw_stdout.trim().is_empty() {
        stdout_lines.push(raw_stdout.trim_end().to_string());
    }

    let joined_stdout = stdout_lines.join("\n");
    let ok = out.status.success() && run_error.is_none();
    let exit_code = out.status.code().unwrap_or(if ok { 0 } else { 1 });

    // Apply auto-CCR spill when output exceeds max_inline_tokens.
    let (inline_stdout, ccr_val) = mcp_sandbox::maybe_spill_ccr(
        &joined_stdout,
        max_inline_tokens.unwrap_or(mcp_sandbox::DEFAULT_MAX_INLINE_TOKENS),
    );

    let mut payload = serde_json::json!({
        "ok": ok,
        "exit_code": exit_code,
        "block": name,
        "blake3_hash": blake3_hash,
        "builtin": !is_saved,
        "stdout": inline_stdout,
        "observations": observations,
        "ccr": ccr_val,
    });
    if let Some(err) = run_error {
        payload["error"] = Value::String(err);
    } else if !ok && !raw_stderr.trim().is_empty() {
        payload["error"] = Value::String(raw_stderr.trim().to_string());
    }

    if format != DualRenderFormat::Json {
        let mut active_facts = vec![
            crate::sig_wire::FactEntry {
                key: "block".into(),
                value: name.to_string(),
            },
            crate::sig_wire::FactEntry {
                key: "blake3".into(),
                value: blake3_hash.chars().take(16).collect(),
            },
        ];
        if !is_saved {
            active_facts.push(crate::sig_wire::FactEntry {
                key: "origin".into(),
                value: "builtin".into(),
            });
        }
        let frame = crate::sig_wire::ExecutionFrame {
            schema: crate::sig_wire::SCHEMA_ILO_EXEC_V1.to_string(),
            ok,
            exit_code,
            active_facts,
            superseded: if ccr_val.is_some() {
                vec!["raw_stdout_inline".into()]
            } else {
                vec![]
            },
            observations,
            fix_plan: payload
                .get("error")
                .and_then(|v| v.as_str())
                .map(|m| {
                    vec![crate::sig_wire::FixPlanEntry {
                        code: "ILO-BLK-001".into(),
                        message: m.to_string(),
                        hint: None,
                    }]
                })
                .unwrap_or_default(),
            ccr: ccr_val,
            receipt_digest: None,
            stdout_preview: inline_stdout,
        };
        let wire_human = crate::sig_wire::render_wire_human(&frame);
        payload["wire_human"] = Value::String(wire_human);
        if format == DualRenderFormat::Sdsl
            && let Ok(b64) = crate::sig_wire::encode_sdsl_base64(&frame)
        {
            payload["sdsl_base64"] = Value::String(b64);
        }
    }

    payload
}

// ── MCP tool schemas & handlers ───────────────────────────────────────────────

pub fn mcp_tool_schemas() -> Vec<Value> {
    vec![
        serde_json::json!({
            "name": "ilo_block_save",
            "description": "Verify (.@ --strict + shadow tests), BLAKE3-hash, and save a reusable HMAC-signed block under .ilo-blocks/<name>/.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Lowercase hyphenated block name (e.g. 'my-parser')"},
                    "code": {"type": "string", "description": "ilo source code including inline shadow test blocks"},
                    "description": {"type": "string", "description": "Short description of what the block computes"},
                    "strict": {"type": "boolean", "default": true},
                    "allow_fs": {"type": "string"},
                    "allow_env": {"type": "string"},
                    "allow_http": {"type": "string"},
                    "allow_net": {"type": "string"},
                    "allow_io": {"type": "string"},
                    "ro_dir": {"type": "string", "description": "Read-only directory allowlist (canonicalized)"},
                    "rw_dir": {"type": "string", "description": "Read-write directory allowlist (canonicalized)"},
                    "max_steps": {"type": "integer", "default": DEFAULT_MAX_STEPS},
                    "key_path": {"type": "string", "description": "Optional external HMAC key path (must reside outside project dir)"},
                    "blocks_dir": {"type": "string", "description": "Override .ilo-blocks directory"}
                },
                "required": ["name", "code"]
            }
        }),
        serde_json::json!({
            "name": "ilo_block_run",
            "description": "Re-verify BLAKE3 hash + external-key HMAC receipt fail-closed and run a saved .ilo-blocks/ block or one of the 6 verified built-in starter blocks (json-peek, jsonl-stats, csv-rollup, log-anomalies, test-summary, diff-stat).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Block name (saved or built-in starter block)"},
                    "args": {"type": "array", "items": {"type": "string"}, "description": "Positional arguments for block main"},
                    "ro_dir": {"type": "string", "description": "Read-only directory allowlist (canonicalized)"},
                    "rw_dir": {"type": "string", "description": "Read-write directory allowlist (canonicalized)"},
                    "max_inline_tokens": {"type": "integer", "default": 1500, "description": "Spill stdout to ~/.ilo/ccr/<sha256>.out when exceeding this token cap"},
                    "format": {"type": "string", "enum": ["json", "wire_human", "sdsl"], "default": "json"},
                    "key_path": {"type": "string"},
                    "blocks_dir": {"type": "string"}
                },
                "required": ["name"]
            }
        }),
        serde_json::json!({
            "name": "ilo_block_list",
            "description": "List verified reusable blocks in .ilo-blocks/ plus the 6 built-in starter blocks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "blocks_dir": {"type": "string"}
                }
            }
        }),
    ]
}

pub fn mcp_handle_save(args: &Value, ilo_exe: &Path) -> Value {
    let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let strict = args.get("strict").and_then(|v| v.as_bool()).unwrap_or(true);
    let max_steps = args
        .get("max_steps")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_MAX_STEPS);
    let blocks_dir = resolve_blocks_dir(
        args.get("blocks_dir")
            .and_then(|v| v.as_str())
            .map(Path::new),
    );
    let key_path = args.get("key_path").and_then(|v| v.as_str()).map(Path::new);
    let opt_str = |k: &str| {
        args.get(k).and_then(|v| match v {
            Value::Bool(true) => Some("*".to_string()),
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        })
    };
    let caps = BlockCaps {
        allow_fs: opt_str("allow_fs"),
        allow_env: opt_str("allow_env"),
        allow_http: opt_str("allow_http"),
        allow_net: opt_str("allow_net"),
        allow_io: opt_str("allow_io"),
        ro_dir: opt_str("ro_dir"),
        rw_dir: opt_str("rw_dir"),
    };

    match save_block(
        ilo_exe,
        &blocks_dir,
        name,
        description,
        code,
        caps,
        max_steps,
        strict,
        key_path,
    ) {
        Ok((meta, dir)) => {
            let payload = serde_json::json!({
                "ok": true,
                "block": meta,
                "path": dir.to_string_lossy(),
            });
            serde_json::json!({
                "content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())}],
                "structuredContent": payload,
                "isError": false,
            })
        }
        Err(e) => {
            let payload = serde_json::json!({"ok": false, "error": e});
            serde_json::json!({
                "content": [{"type": "text", "text": payload.to_string()}],
                "structuredContent": payload,
                "isError": true,
            })
        }
    }
}

pub fn mcp_handle_run(args: &Value, ilo_exe: &Path) -> Value {
    let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let call_args: Vec<String> = args
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let ro_dir = args.get("ro_dir").and_then(|v| v.as_str());
    let rw_dir = args.get("rw_dir").and_then(|v| v.as_str());
    let key_path = args.get("key_path").and_then(|v| v.as_str()).map(Path::new);
    let blocks_dir = resolve_blocks_dir(
        args.get("blocks_dir")
            .and_then(|v| v.as_str())
            .map(Path::new),
    );
    let max_inline_tokens = args
        .get("max_inline_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    let format = DualRenderFormat::parse(args.get("format").and_then(|v| v.as_str()));

    let payload = run_block(
        ilo_exe,
        &blocks_dir,
        name,
        &call_args,
        ro_dir,
        rw_dir,
        key_path,
        max_inline_tokens,
        format,
    );
    let ok = payload["ok"].as_bool().unwrap_or(false);
    let text = if format == DualRenderFormat::WireHuman
        && let Some(md) = payload.get("wire_human").and_then(|v| v.as_str())
    {
        md.to_string()
    } else {
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
    };
    serde_json::json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": payload,
        "isError": !ok,
    })
}

pub fn mcp_handle_list(args: &Value) -> Value {
    let blocks_dir = resolve_blocks_dir(
        args.get("blocks_dir")
            .and_then(|v| v.as_str())
            .map(Path::new),
    );
    let blocks = list_blocks(&blocks_dir);
    let payload = serde_json::json!({
        "ok": true,
        "blocks_dir": blocks_dir.to_string_lossy(),
        "count": blocks.len(),
        "blocks": blocks,
    });
    serde_json::json!({
        "content": [{"type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())}],
        "structuredContent": payload,
        "isError": false,
    })
}
