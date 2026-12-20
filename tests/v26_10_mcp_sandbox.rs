//! ilo v26.10 — End-to-end JSON-RPC 2.0 stdio integration tests for the
//! zero-Docker `ilo_sandbox_run` MCP tool inside `ilo mcp`.
//!
//! Spawns the real `ilo mcp` binary over piped stdin/stdout and verifies:
//! 1. `tools/list` advertises `ilo_sandbox_run` with full JSON Schema.
//! 2. Allowed pure run with shadow tests + `#observe` + external `key_path` +
//!    `receipt_path` returns `ok: true`, captured `stdout`, captured `#observe`
//!    records, `tests_passed`, `engines_verified`, and a valid HMAC receipt
//!    verified by `ilo receipt verify`.
//! 3. Denied `rd` (fs) and `env-or` (env) under default sandbox (`allow_fs: false`,
//!    `allow_env: false`) fail closed.
//! 4. Allowed `env-or` when `allow_env: true` (and `rd` when `allow_fs: true`) succeeds.
//! 5. Infinite / heavy loop hits `max_steps` cap (`ILO-R018`) fail-closed while
//!    keeping the MCP server alive for subsequent requests.
//! 6. Default `strict: true` rejects unhandled `R` (`ILO-W060`) fail-closed.
//! 7. In-project `key_path` is refused fail-closed with `ILO-R701`.

use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

/// Write a deterministic low-entropy test HMAC key (0 gitleaks hits).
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
    fn spawn(cwd: Option<&Path>, home_override: Option<&Path>) -> Self {
        let mut cmd = Command::new(ilo_bin());
        cmd.arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_remove("ILO_RECEIPT_KEY");
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        if let Some(h) = home_override {
            cmd.env("HOME", h);
        }
        let mut child = cmd.spawn().expect("failed to spawn `ilo mcp`");
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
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
        writeln!(self.stdin, "{req}").expect("write json-rpc request");
        self.stdin.flush().expect("flush stdin");

        let mut line = String::new();
        let n = self
            .stdout
            .read_line(&mut line)
            .expect("read json-rpc response");
        assert!(
            n > 0,
            "ilo mcp closed stdout unexpectedly for method={method}"
        );
        let resp: Value =
            serde_json::from_str(line.trim()).expect("response line must be valid JSON");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], id);
        resp
    }

    fn call_sandbox(&mut self, arguments: Value) -> (bool, Value) {
        let resp = self.request(
            "tools/call",
            serde_json::json!({
                "name": "ilo_sandbox_run",
                "arguments": arguments,
            }),
        );
        let result = &resp["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .expect("content[0].text must be a JSON string");
        let parsed: Value = serde_json::from_str(text).expect("content[0].text must parse as JSON");
        // Verify structuredContent matches text JSON verbatim.
        assert_eq!(result["structuredContent"], parsed);
        (is_error, parsed)
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_tools_list_advertises_ilo_sandbox_run_with_full_schema() {
    let fake_home = TempDir::new().unwrap();
    let mut mcp = McpSession::spawn(None, Some(fake_home.path()));

    let init = mcp.request("initialize", serde_json::json!({}));
    assert_eq!(init["result"]["serverInfo"]["name"], "ilo");

    let list = mcp.request("tools/list", serde_json::json!({}));
    let tools = list["result"]["tools"]
        .as_array()
        .expect("tools array must be present");

    let sandbox_tool = tools
        .iter()
        .find(|t| t["name"] == "ilo_sandbox_run")
        .expect("ilo_sandbox_run must be advertised in tools/list");

    let schema = &sandbox_tool["inputSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], serde_json::json!(["code"]));

    let props = schema["properties"]
        .as_object()
        .expect("inputSchema.properties must be an object");
    for (name, expected_type) in [
        ("code", "string"),
        ("strict", "boolean"),
        ("cross_engine", "boolean"),
        ("allow_fs", "boolean"),
        ("allow_env", "boolean"),
        ("allow_http", "boolean"),
        ("allow_net", "boolean"),
        ("allow_io", "boolean"),
        ("max_steps", "integer"),
        ("receipt_path", "string"),
        ("key_path", "string"),
    ] {
        assert!(props.contains_key(name), "missing property '{name}'");
        assert_eq!(
            props[name]["type"], expected_type,
            "property '{name}' has wrong type"
        );
    }
    assert_eq!(props["strict"]["default"], true);
    assert_eq!(props["cross_engine"]["default"], false);
    assert_eq!(props["allow_fs"]["default"], false);
    assert_eq!(props["allow_env"]["default"], false);
    assert_eq!(props["allow_http"]["default"], false);
    assert_eq!(props["allow_net"]["default"], false);
    assert_eq!(props["allow_io"]["default"], false);
    assert_eq!(props["max_steps"]["default"], 100000);
}

#[test]
fn mcp_sandbox_pure_run_with_tests_observe_cross_engine_and_verified_receipt() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();

    let key_path = write_test_key(key_dir.path(), "ext.key", 'a');
    let receipt_path = proj.path().join("sandbox_receipt.json");

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let _ = mcp.request("initialize", serde_json::json!({}));

    let code = "\
dbl x:n>n
  v=#observe \"doubled\" *x 2
  v
test dbl { ok dbl 3 6; ok dbl 5 10 }
main>n /io
  prnt \"sandbox-ok\"
  dbl 7
";

    let (is_err, payload) = mcp.call_sandbox(serde_json::json!({
        "code": code,
        "strict": true,
        "cross_engine": true,
        "receipt_path": receipt_path.to_str().unwrap(),
        "key_path": key_path.to_str().unwrap(),
    }));

    assert!(!is_err, "pure sandbox run must succeed; payload={payload}");
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(payload["tests_passed"], 2);
    assert_eq!(
        payload["engines_verified"],
        serde_json::json!(["interp", "vm"])
    );
    assert!(
        payload["stdout"].as_str().unwrap().contains("sandbox-ok"),
        "expected captured prnt stdout; got {:?}",
        payload["stdout"]
    );
    assert!(
        payload["stdout"].as_str().unwrap().contains("14"),
        "expected captured main return value; got {:?}",
        payload["stdout"]
    );

    let obs = payload["observations"]
        .as_array()
        .expect("observations array");
    // 2 shadow test calls + 1 main call = 3 #observe records.
    assert!(
        obs.len() >= 3,
        "expected >= 3 #observe records (tests + main); got {obs:?}"
    );
    assert!(
        obs.iter()
            .any(|o| o["kind"] == "observe" && o["label"] == "doubled" && o["value"] == 14),
        "expected observe record for dbl(7)=14; got {obs:?}"
    );

    assert_eq!(payload["receipt_path"], receipt_path.to_str().unwrap());
    assert!(receipt_path.is_file(), "receipt file must be written");
    assert_eq!(payload["receipt"]["tests_passed"], 2);
    assert_eq!(payload["receipt"]["strict_mode"], true);
    assert_eq!(
        payload["receipt"]["engines_verified"],
        serde_json::json!(["interp", "vm"])
    );

    // Verify the written receipt using `ilo receipt verify` CLI.
    let verify_out = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .env_remove("ILO_RECEIPT_KEY")
        .output()
        .expect("run ilo receipt verify");
    let v_stdout = String::from_utf8_lossy(&verify_out.stdout);
    let v_stderr = String::from_utf8_lossy(&verify_out.stderr);
    assert!(
        verify_out.status.success(),
        "ilo receipt verify must succeed; stdout={v_stdout} stderr={v_stderr}"
    );
    let verified: Value = serde_json::from_str(v_stdout.trim()).unwrap();
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["tests_passed"], 2);
    assert_eq!(
        verified["engines_verified"],
        serde_json::json!(["interp", "vm"])
    );
}

#[test]
fn mcp_sandbox_denies_fs_and_env_by_default_and_allows_when_enabled() {
    let proj = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();
    let sample_file = proj.path().join("secret.txt");
    std::fs::write(&sample_file, "sandbox-file-body").unwrap();

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let _ = mcp.request("initialize", serde_json::json!({}));

    // 1. Denied `rd` under default sandbox (`allow_fs: false`).
    let rd_code = format!("main>R t t /fs;rd \"{}\"\n", sample_file.display());
    let (rd_denied_err, rd_denied) = mcp.call_sandbox(serde_json::json!({
        "code": rd_code,
    }));
    assert!(rd_denied_err, "rd must fail closed under default sandbox");
    assert_eq!(rd_denied["ok"], false);
    assert_ne!(rd_denied["exit_code"], 0);
    let rd_diag_str = rd_denied["diagnostics"].to_string();
    assert!(
        rd_diag_str.contains("ILO-CAP-001"),
        "expected ILO-CAP-001 in diagnostics; got {rd_denied}"
    );

    // 2. Denied `env-or` under default sandbox (`allow_env: false`).
    let env_code = "main>t /io;env-or \"PATH\" \"fallback\"\n";
    let (env_denied_err, env_denied) = mcp.call_sandbox(serde_json::json!({
        "code": env_code,
    }));
    assert!(
        env_denied_err,
        "env-or must fail closed under default sandbox"
    );
    assert_eq!(env_denied["ok"], false);
    assert_ne!(env_denied["exit_code"], 0);
    let env_diag_str = env_denied["diagnostics"].to_string();
    assert!(
        env_diag_str.contains("ILO-CAP-001") || env_diag_str.contains("ILO-R019"),
        "expected ILO-CAP-001/ILO-R019 in diagnostics; got {env_denied}"
    );

    // 3. Allowed `env-or` when `allow_env: true` succeeds!
    let (env_ok_err, env_ok) = mcp.call_sandbox(serde_json::json!({
        "code": env_code,
        "allow_env": true,
    }));
    assert!(
        !env_ok_err,
        "env-or with allow_env=true must succeed; got {env_ok}"
    );
    assert_eq!(env_ok["ok"], true);
    assert_eq!(env_ok["exit_code"], 0);
    assert!(
        !env_ok["stdout"].as_str().unwrap().trim().is_empty(),
        "expected non-empty PATH output; got {env_ok}"
    );

    // 4. Allowed `rd` when `allow_fs: true` succeeds!
    let (rd_ok_err, rd_ok) = mcp.call_sandbox(serde_json::json!({
        "code": rd_code,
        "allow_fs": true,
    }));
    assert!(
        !rd_ok_err,
        "rd with allow_fs=true must succeed; got {rd_ok}"
    );
    assert_eq!(rd_ok["ok"], true);
    assert!(
        rd_ok["stdout"]
            .as_str()
            .unwrap()
            .contains("sandbox-file-body"),
        "expected file contents; got {rd_ok}"
    );
}

#[test]
fn mcp_sandbox_enforces_max_steps_strict_mode_and_external_key_boundary() {
    let proj = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();
    std::fs::create_dir(proj.path().join(".git")).unwrap();

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let _ = mcp.request("initialize", serde_json::json!({}));

    // 1. Heavy/infinite loop hits `max_steps` cap cleanly (`ILO-R018`), and MCP server stays alive!
    let spin_code = "main>n;total=0;@i 0..1000000{total=+total i};total\n";
    let (spin_err, spin_res) = mcp.call_sandbox(serde_json::json!({
        "code": spin_code,
        "max_steps": 100,
    }));
    assert!(spin_err, "runaway loop must fail closed on max_steps");
    assert_eq!(spin_res["ok"], false);
    assert_ne!(spin_res["exit_code"], 0);
    assert!(
        spin_res["diagnostics"].to_string().contains("ILO-R018"),
        "expected ILO-R018 step budget error; got {spin_res}"
    );

    // 2. Default `strict: true` rejects unhandled `R` (`ILO-W060`) fail-closed!
    let unhandled_r_code = "f x:t>n;num x;42\nmain>n;f \"12\"\n";
    let (strict_err, strict_res) = mcp.call_sandbox(serde_json::json!({
        "code": unhandled_r_code,
    }));
    assert!(strict_err, "default strict=true must reject unhandled R");
    assert_eq!(strict_res["ok"], false);
    assert_ne!(strict_res["exit_code"], 0);
    assert!(
        strict_res["diagnostics"].to_string().contains("ILO-W060"),
        "expected ILO-W060 in diagnostics; got {strict_res}"
    );

    // 3. In-project `key_path` is refused fail-closed with `ILO-R701` (no receipt written)!
    let bad_key = write_test_key(proj.path(), "in_project.key", 'z');
    let bad_receipt = proj.path().join("must_not_write.json");
    let (key_err, key_res) = mcp.call_sandbox(serde_json::json!({
        "code": "main>n;42\n",
        "key_path": bad_key.to_str().unwrap(),
        "receipt_path": bad_receipt.to_str().unwrap(),
    }));
    assert!(key_err, "in-project key_path must fail closed");
    assert_eq!(key_res["ok"], false);
    assert_eq!(key_res["receipt"], Value::Null);
    assert!(
        !bad_receipt.exists(),
        "receipt file must NOT be written when key_path is in-project"
    );
    assert!(
        key_res["diagnostics"].to_string().contains("ILO-R701"),
        "expected ILO-R701 in diagnostics; got {key_res}"
    );

    // 4. Even without `receipt_path`, an in-project `key_path` is refused with `ILO-R701`!
    let (key_only_err, key_only_res) = mcp.call_sandbox(serde_json::json!({
        "code": "main>n;42\n",
        "key_path": bad_key.to_str().unwrap(),
    }));
    assert!(
        key_only_err,
        "in-project key_path without receipt_path must fail closed"
    );
    assert!(
        key_only_res["diagnostics"].to_string().contains("ILO-R701"),
        "expected ILO-R701; got {key_only_res}"
    );

    // 5. Prove MCP server is STILL responsive after all errors and aborts!
    let (ok_after_err, ok_after) = mcp.call_sandbox(serde_json::json!({
        "code": "main>n;+20 22\n",
    }));
    assert!(
        !ok_after_err,
        "follow-up valid run should succeed; got {ok_after}"
    );
    assert_eq!(ok_after["ok"], true);
    assert_eq!(ok_after["stdout"], "42");
}

#[test]
fn mcp_sandbox_handles_test_only_modules_infinite_while_and_inline_receipts() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();
    let key_path = write_test_key(key_dir.path(), "inline.key", 'd');

    let mut mcp = McpSession::spawn(Some(proj.path()), Some(fake_home.path()));
    let _ = mcp.request("initialize", serde_json::json!({}));

    // 1. Parameterized functions + shadow tests with NO `main` -> succeeds cleanly, no key -> receipt is null.
    let lib_code = "add a:n b:n>n;+a b\ntest add { ok add 1 2 3; ok add 4 5 9 }\n";
    let (lib_err, lib_res) = mcp.call_sandbox(serde_json::json!({
        "code": lib_code,
        "cross_engine": true,
    }));
    assert!(!lib_err, "test-only module must succeed; got {lib_res}");
    assert_eq!(lib_res["ok"], true);
    assert_eq!(lib_res["tests_passed"], 2);
    assert_eq!(
        lib_res["engines_verified"],
        serde_json::json!(["interp", "vm"])
    );
    assert_eq!(lib_res["receipt"], Value::Null);
    assert_eq!(lib_res["receipt_path"], Value::Null);

    // 2. External `key_path` WITHOUT `receipt_path` returns inline signed receipt object.
    let (inline_err, inline_res) = mcp.call_sandbox(serde_json::json!({
        "code": lib_code,
        "key_path": key_path.to_str().unwrap(),
    }));
    assert!(
        !inline_err,
        "inline receipt run must succeed; got {inline_res}"
    );
    assert_eq!(inline_res["ok"], true);
    assert_eq!(inline_res["receipt_path"], Value::Null);
    assert!(
        inline_res["receipt"]["hmac_sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 64),
        "expected inline signed receipt; got {inline_res}"
    );

    // 3. Unbounded `wh true` infinite loop terminates fail-closed with ILO-R018.
    let inf_code = "main>n;k=0;wh true{k=+k 1};k\n";
    let (inf_err, inf_res) = mcp.call_sandbox(serde_json::json!({
        "code": inf_code,
        "max_steps": 50,
    }));
    assert!(inf_err, "infinite while loop must abort fail-closed");
    assert_eq!(inf_res["ok"], false);
    assert!(
        inf_res["diagnostics"].to_string().contains("ILO-R018"),
        "expected ILO-R018; got {inf_res}"
    );
}
