//! Phase 2B integration tests — Verified Code Mode + Auto-CCR + `.ilo-blocks/`
//! + `ilo_graph_slice` + native `sig-dsl` dual-render output + `--ro-dir`/`--rw-dir`.

use base64::Engine as _;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn write_test_key(dir: &Path, name: &str, ch: char) -> PathBuf {
    let key_path = dir.join(name);
    let body: String = std::iter::repeat_n(ch, 32).collect();
    std::fs::write(&key_path, format!("{body}\n")).unwrap();
    key_path
}

struct McpSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpSession {
    fn spawn(cwd: Option<&Path>, home: Option<&Path>) -> Self {
        let mut cmd = Command::new(ilo_bin());
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("ILO_RECEIPT_KEY");
        if let Some(d) = cwd {
            cmd.current_dir(d);
        }
        if let Some(h) = home {
            cmd.env("HOME", h);
        }
        let mut child = cmd.spawn().expect("spawn ilo mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "ilo mcp closed stdout for {method}");
        serde_json::from_str(line.trim()).unwrap()
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, String, Value) {
        let resp = self.request(
            "tools/call",
            serde_json::json!({"name": name, "arguments": arguments}),
        );
        let result = &resp["result"];
        let is_err = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let structured = result["structuredContent"].clone();
        (is_err, text, structured)
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn p2b_ro_dir_and_rw_dir_enforce_canonical_read_write_boundaries() {
    let ro = TempDir::new().unwrap();
    let rw = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();

    let ro_file = ro.path().join("data.txt");
    let ro_write_target = ro.path().join("nope.txt");
    let rw_file = rw.path().join("out.txt");
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&ro_file, "hello-ro").unwrap();
    std::fs::write(&outside_file, "secret").unwrap();

    // 1. --ro-dir allows reading inside ro_dir
    let src_read_ro = format!("main>R t t /fs;rd \"{}\"", ro_file.display());
    let out = Command::new(ilo_bin())
        .args([
            "run",
            "--strict",
            &format!("--ro-dir={}", ro.path().display()),
            &src_read_ro,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read inside --ro-dir should pass; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("hello-ro"));

    // 2. --ro-dir denies writing inside ro_dir
    let src_write_ro = format!(
        "main>R t t /fs;wr \"{}\" \"bad\"",
        ro_write_target.display()
    );
    let out = Command::new(ilo_bin())
        .args([
            "run",
            "--strict",
            &format!("--ro-dir={}", ro.path().display()),
            &src_write_ro,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "write inside --ro-dir must fail closed"
    );
    assert!(!ro_write_target.exists());

    // 3. --ro-dir denies reading outside ro_dir
    let src_read_out = format!("main>R t t /fs;rd \"{}\"", outside_file.display());
    let out = Command::new(ilo_bin())
        .args([
            "run",
            "--strict",
            &format!("--ro-dir={}", ro.path().display()),
            &src_read_out,
        ])
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "read outside --ro-dir must fail closed"
    );

    // 4. --rw-dir allows BOTH write and read inside rw_dir
    let src_rw = format!(
        "main>R t t /fs\n  _ = wr! \"{p}\" \"written-ok\"\n  rd \"{p}\"",
        p = rw_file.display()
    );
    let out = Command::new(ilo_bin())
        .args([
            "run",
            "--strict",
            &format!("--rw-dir={}", rw.path().display()),
            &src_rw,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "read+write inside --rw-dir should pass; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("written-ok"));
}

#[test]
fn p2b_auto_ccr_spills_large_stdout_and_matches_receipt_sha256() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();
    let key_path = write_test_key(key_dir.path(), "ext.key", 'b');
    let receipt_path = proj.path().join("ccr_receipt.json");

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let init = mcp.request("initialize", serde_json::json!({}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");

    // Emit 80 noisy lines (~600 tokens) with max_inline_tokens=60 -> must spill to CCR
    let code = r#"main>n /io
  @i 0..80{prnt fmt "event-line-{} status=ok payload=abcdefghijklmnopqrstuvwxyz" i}
  80
"#;

    let (is_err, _text, payload) = mcp.call_tool(
        "ilo_sandbox_run",
        serde_json::json!({
            "code": code,
            "max_inline_tokens": 60,
            "receipt_path": receipt_path.to_string_lossy(),
            "key_path": key_path.to_string_lossy(),
            "format": "sdsl",
        }),
    );
    assert!(!is_err, "sandbox run failed: {payload}");
    assert_eq!(payload["ok"], true);

    let ccr = &payload["ccr"];
    assert_eq!(ccr["spilled"], true);
    let ccr_path = PathBuf::from(ccr["path"].as_str().unwrap());
    assert!(
        ccr_path.is_file(),
        "CCR spill file must exist at {ccr_path:?}"
    );
    let raw_bytes = std::fs::read(&ccr_path).unwrap();
    let mut hasher = Sha256::new();
    hasher.update(&raw_bytes);
    let disk_sha = hex::encode(hasher.finalize());
    assert_eq!(ccr["sha256"].as_str().unwrap(), disk_sha);
    assert_eq!(
        payload["receipt"]["stdout_sha256"].as_str().unwrap(),
        disk_sha,
        "receipt stdout_sha256 must match exact full spilled CCR bytes"
    );

    // Inline stdout must be bounded preview, not the full 80-line dump
    let inline = payload["stdout"].as_str().unwrap();
    assert!(inline.contains("[CCR spilled:"));
    assert!(inline.len() < raw_bytes.len());

    // SDSL dual-render frame must decode cleanly and match wire_human
    let b64 = payload["sdsl_base64"].as_str().unwrap();
    let wire_bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap();
    let decoded = ilo::sig_wire::decode_sdsl_bytes(&wire_bytes).unwrap();
    assert!(decoded.ok);
    assert!(decoded.ccr.is_some());
    let wire_human = payload["wire_human"].as_str().unwrap();
    assert!(wire_human.contains("## CCR Pointer"));
    assert!(wire_human.contains("## Receipt"));
}

#[test]
fn p2b_all_six_starter_blocks_strict_check_and_execute_under_ro_dir() {
    let fixtures = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();

    // Verify every single built-in starter block passes `ilo check --strict --sandbox`
    for spec in ilo::blocks::BUILTIN_BLOCKS {
        let p = fixtures.path().join(format!("{}.@", spec.name));
        std::fs::write(&p, spec.source).unwrap();
        let out = Command::new(ilo_bin())
            .args(["check", "--strict", "--sandbox", p.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "starter block '{}' failed `ilo check --strict --sandbox`:\nstdout={}\nstderr={}",
            spec.name,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    // Write realistic fixtures for all 6 starter blocks
    let json_p = fixtures.path().join("sample.json");
    std::fs::write(
        &json_p,
        r#"[{"id":1,"service":"auth","latency":12},{"id":2,"service":"pay","latency":95}]"#,
    )
    .unwrap();

    let jsonl_p = fixtures.path().join("events.jsonl");
    std::fs::write(
        &jsonl_p,
        "{\"level\":\"info\",\"msg\":\"ok\"}\n{\"level\":\"error\",\"msg\":\"boom\"}\ncorrupt\n{\"level\":\"error\",\"msg\":\"boom2\"}\n",
    )
    .unwrap();

    let csv_p = fixtures.path().join("sales.csv");
    std::fs::write(&csv_p, "region,amount\nnorth,10.5\nsouth,5\nnorth,4.5\n").unwrap();

    let log_p = fixtures.path().join("app.log");
    std::fs::write(
        &log_p,
        "INFO start\nWARN retry 1\nERROR db down\nERROR db down\nPANIC oom\n",
    )
    .unwrap();

    let test_p = fixtures.path().join("cargo.log");
    std::fs::write(
        &test_p,
        "test foo ... ok\ntest bar ... FAILED\ntest baz ... ok\n",
    )
    .unwrap();

    let diff_p = fixtures.path().join("changes.diff");
    std::fs::write(
        &diff_p,
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,3 @@\n+pub mod blocks;\n-old\n+pub mod sig_wire;\n",
    )
    .unwrap();

    let ro = fixtures.path().to_string_lossy().to_string();
    let mut mcp = McpSession::spawn(Some(fixtures.path()), Some(fake_home.path()));
    let _ = mcp.request(
        "initialize",
        serde_json::json!({"protocolVersion": "2024-11-05"}),
    );

    let cases: Vec<(&str, Vec<String>, &str)> = vec![
        (
            "json-peek",
            vec![json_p.to_string_lossy().into()],
            "type=array len=2 item-keys=id,latency,service",
        ),
        (
            "jsonl-stats",
            vec![jsonl_p.to_string_lossy().into(), "level".into()],
            "total=4 valid=3 bad=1 level:[error=2,info=1]",
        ),
        (
            "csv-rollup",
            vec![csv_p.to_string_lossy().into()],
            "rows=3 groups=2 [north=15.00,south=5.00]",
        ),
        (
            "log-anomalies",
            vec![log_p.to_string_lossy().into()],
            "lines=5 panic=1 error=2 warn=1 distinct=3",
        ),
        (
            "test-summary",
            vec![test_p.to_string_lossy().into()],
            "passed=2 failed=1",
        ),
        (
            "diff-stat",
            vec![diff_p.to_string_lossy().into()],
            "files=1 +2 -1 [src/lib.rs:+2 -1]",
        ),
    ];

    for (name, args, expect) in cases {
        let (is_err, _text, payload) = mcp.call_tool(
            "ilo_block_run",
            serde_json::json!({
                "name": name,
                "args": args,
                "ro_dir": ro,
            }),
        );
        assert!(!is_err, "starter block '{name}' failed: {payload}");
        let stdout = payload["stdout"].as_str().unwrap();
        assert!(
            stdout.contains(expect),
            "starter block '{name}' output mismatch:\nexpected substring: {expect}\ngot: {stdout}"
        );
    }
}

#[test]
fn p2b_saved_block_verify_run_and_tamper_rejection_plus_graph_slice() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();
    let key_path = write_test_key(key_dir.path(), "blk.key", 'c');
    let blocks_dir = proj.path().join(".ilo-blocks");

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let init = mcp.request(
        "initialize",
        serde_json::json!({"protocolVersion": "2024-11-05"}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");

    // 1. Save a custom block via MCP
    let code = r#"sq x:n>n;*x x
test sq { ok sq 4 16 }
main x:n>n;sq x
"#;
    let (is_err, _t, saved) = mcp.call_tool(
        "ilo_block_save",
        serde_json::json!({
            "name": "square-num",
            "code": code,
            "description": "Square a number",
            "key_path": key_path.to_string_lossy(),
            "blocks_dir": blocks_dir.to_string_lossy(),
        }),
    );
    assert!(!is_err, "ilo_block_save failed: {saved}");
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["block"]["blake3_hash"].as_str().unwrap().len(), 64);

    // 2. List blocks includes saved block + 6 built-ins = 7
    let (is_err, _t, listed) = mcp.call_tool(
        "ilo_block_list",
        serde_json::json!({"blocks_dir": blocks_dir.to_string_lossy()}),
    );
    assert!(!is_err);
    assert_eq!(listed["count"], 7);

    // 3. Run saved block succeeds
    let (is_err, _t, ran) = mcp.call_tool(
        "ilo_block_run",
        serde_json::json!({
            "name": "square-num",
            "args": ["9"],
            "key_path": key_path.to_string_lossy(),
            "blocks_dir": blocks_dir.to_string_lossy(),
            "format": "wire_human",
        }),
    );
    assert!(!is_err, "ilo_block_run failed: {ran}");
    assert_eq!(ran["stdout"], "81");
    assert!(
        ran["wire_human"]
            .as_str()
            .unwrap()
            .contains("## Active Facts")
    );

    // 4. Tamper with saved block source -> MUST fail closed (ILO-R702) before running!
    let saved_src = blocks_dir.join("square-num").join("source.@");
    std::fs::write(&saved_src, "sq x:n>n;+x 1\nmain x:n>n;sq x\n").unwrap();
    let (is_err, _t, tampered) = mcp.call_tool(
        "ilo_block_run",
        serde_json::json!({
            "name": "square-num",
            "args": ["9"],
            "key_path": key_path.to_string_lossy(),
            "blocks_dir": blocks_dir.to_string_lossy(),
        }),
    );
    assert!(is_err, "tampered block must fail closed");
    assert!(
        tampered["error"].as_str().unwrap().contains("ILO-R702"),
        "expected ILO-R702 tamper rejection, got: {tampered}"
    );

    // 5. `ilo_graph_slice` returns target fn + signature_edges even under tight budget
    let multi_src = r#"type item{id:n;val:n}
leaf a:n>n;+a 1
mid a:n>n;+ (leaf a) (leaf a)
top it:item>n;mid (+ it.id it.val)
unrelated z:n>n;*z 99
"#;
    let (is_err, _t, sliced) = mcp.call_tool(
        "ilo_graph_slice",
        serde_json::json!({
            "code": multi_src,
            "target_fn": "top",
            "max_tokens": 12,
        }),
    );
    assert!(!is_err, "ilo_graph_slice failed: {sliced}");
    let slice = &sliced["slice"];
    assert_eq!(slice["root"], "top");
    let edges = slice["signature_edges"].as_object().unwrap();
    assert!(
        edges.contains_key("mid"),
        "must retain transitive edge 'mid'"
    );
    assert!(
        edges.contains_key("leaf"),
        "must retain transitive edge 'leaf'"
    );
    assert!(
        !edges.contains_key("unrelated"),
        "must exclude unrelated function"
    );

    // 6. `check` with `format: "wire_human"` emits dual-render Fix Plan
    let (is_err, md, chk) = mcp.call_tool(
        "check",
        serde_json::json!({
            "source": "f x:n>n;+x undefined-var",
            "strict": true,
            "format": "wire_human",
        }),
    );
    assert!(is_err);
    assert_eq!(chk["ok"], false);
    assert!(md.contains("## Fix Plan"));
    assert!(md.contains("ILO-T004"));
}
