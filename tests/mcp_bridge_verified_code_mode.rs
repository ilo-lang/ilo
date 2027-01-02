//! Integration tests for Phase 2 Verified Code Mode (`ilo mcp-bridge` +
//! `ilo run --mcp-manifest --sandbox --allow-tool --max-tool-calls --mock-tools --receipt`).

use std::path::PathBuf;
use std::process::Command;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn sample_manifest() -> &'static str {
    r#"{
  "tools": [
    {
      "name": "crm.get_customer",
      "description": "Fetch customer profile JSON",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" },
          "auth_token": { "type": "string" }
        },
        "required": ["customer_id", "auth_token"]
      }
    },
    {
      "name": "orders.list_recent",
      "description": "List recent order totals CSV",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" },
          "limit": { "type": "integer" }
        },
        "required": ["customer_id"]
      }
    },
    {
      "name": "risk.score_account",
      "description": "Return risk tier for total spend",
      "inputSchema": {
        "type": "object",
        "properties": {
          "tier": { "type": "string" },
          "total_spend": { "type": "number" }
        },
        "required": ["tier", "total_spend"]
      }
    },
    {
      "name": "admin.delete_account",
      "description": "Destructive account wipe (must remain blocked)",
      "inputSchema": {
        "type": "object",
        "properties": {
          "customer_id": { "type": "string" }
        },
        "required": ["customer_id"]
      }
    }
  ]
}"#
}

fn sample_mocks() -> &'static str {
    r#"{
  "crm.get_customer": {
    "response": "{\"name\":\"Ada\",\"tier\":\"ent\"}"
  },
  "orders.list_recent": {
    "response": "120,450,80"
  },
  "risk.score_account": {
    "cases": [
      { "args": { "tier": "ent", "total_spend": 650 }, "response": "LOW" }
    ],
    "default": { "response": "REVIEW" }
  },
  "admin.delete_account": {
    "response": "DELETED"
  }
}"#
}

#[test]
fn mcp_bridge_stub_clear_and_dense_parse_cleanly() {
    let td = tempfile::TempDir::new().unwrap();
    let manifest = td.path().join("tools.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();

    // --clear stub
    let clear_out = td.path().join("stubs.iloc");
    let st1 = Command::new(ilo_bin())
        .args([
            "mcp-bridge",
            "stub",
            "--manifest",
            manifest.to_str().unwrap(),
            "--clear",
            "-o",
            clear_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        st1.status.success(),
        "stub --clear failed: {}",
        String::from_utf8_lossy(&st1.stderr)
    );
    let clear_text = std::fs::read_to_string(&clear_out).unwrap();
    assert!(clear_text.contains("tool crm_get_customer"));
    assert!(clear_text.contains("/tool:crm.get_customer"));
    assert!(ilo::clear::parse_clear(&clear_text).is_ok());

    // --dense stub
    let dense_out = td.path().join("stubs.@");
    let st2 = Command::new(ilo_bin())
        .args([
            "mcp-bridge",
            "stub",
            "--manifest",
            manifest.to_str().unwrap(),
            "--dense",
            "-o",
            dense_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        st2.status.success(),
        "stub --dense failed: {}",
        String::from_utf8_lossy(&st2.stderr)
    );
    let dense_text = std::fs::read_to_string(&dense_out).unwrap();
    assert!(dense_text.contains("tool crm-get-customer"));
    let chk = Command::new(ilo_bin())
        .args(["check", dense_out.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "generated dense stubs failed ilo check: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
}

#[test]
fn mcp_bridge_multi_tool_workflow_receipt_verify_and_secret_scrubbing() {
    let proj_dir = tempfile::TempDir::new().unwrap();
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_path = key_dir.path().join("external.key");
    std::fs::write(
        &key_path,
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
    )
    .unwrap();

    let manifest = proj_dir.path().join("tools.json");
    let mocks = proj_dir.path().join("mocks.json");
    let receipt = proj_dir.path().join("receipt.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();
    std::fs::write(&mocks, sample_mocks()).unwrap();

    let secret = "sk_live_never_leak_into_receipt_777";
    let iloc_script = proj_dir.path().join("workflow.iloc");
    std::fs::write(
        &iloc_script,
        format!(
            r#"
fn main() -> text {{
  let profile = crm_get_customer("cust_42", "{secret}").unwrap_or("{{}}");
  let name = json_path(profile, "name").unwrap_or("unknown");
  let tier = json_path(profile, "tier").unwrap_or("free");
  let raw_orders = orders_list_recent("cust_42", 5).unwrap_or("");
  let spend = raw_orders.split(",").map(|s| s.trim().parse_num() ?? 0).sum();
  let risk = risk_score_account(tier, spend).unwrap_or("ERR");
  format("customer={{}} tier={{}} spend={{:.0f}} risk={{}}", name, tier, spend, risk)
}}
"#
        ),
    )
    .unwrap();

    let run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer,orders.list_recent,risk.score_account",
            "--max-tool-calls",
            "5",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            iloc_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "workflow.iloc failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "customer=Ada tier=ent spend=650 risk=LOW"
    );

    // Receipt must exist, verify cleanly, contain tool audit fields, and NEVER leak the secret.
    let receipt_raw = std::fs::read_to_string(&receipt).unwrap();
    assert!(
        !receipt_raw.contains(secret),
        "receipt leaked raw secret token!"
    );
    let rjson: serde_json::Value = serde_json::from_str(&receipt_raw).unwrap();
    assert_eq!(rjson["tool_calls_count"], 3);
    assert_eq!(rjson["verdict"], "pass");
    assert_eq!(rjson["exit_code"], 0);
    assert!(
        rjson["tool_calls_digest"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );
    assert!(rjson["def_sig_hashes"]["main"].as_str().is_some());

    let verify_ok = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        verify_ok.status.success(),
        "ilo receipt verify failed:\n{}\n{}",
        String::from_utf8_lossy(&verify_ok.stdout),
        String::from_utf8_lossy(&verify_ok.stderr)
    );

    // Also verify dense .@ script works identically with `--mcp-manifest` + `--receipt`
    let dense_script = proj_dir.path().join("workflow.@");
    std::fs::write(
        &dense_script,
        concat!(
            "main>t;\n",
            "p=default-on-err (crm-get-customer \"cust_42\" \"tok\") \"{}\";\n",
            "nm=default-on-err (jpth p \"name\") \"?\";\n",
            "tr=default-on-err (jpth p \"tier\") \"?\";\n",
            "o=default-on-err (orders-list-recent \"cust_42\" 5) \"\";\n",
            "s=sum (map {x> default-on-err (num (trm x)) 0} (spl o \",\"));\n",
            "r=default-on-err (risk-score-account tr s) \"ERR\";\n",
            "fmt \"{}={:.0f}:{}\" nm s r\n",
        ),
    )
    .unwrap();
    let dense_receipt = proj_dir.path().join("dense_receipt.json");
    let run_dense = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer,orders.list_recent,risk.score_account",
            "--max-tool-calls",
            "5",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            dense_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            dense_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        run_dense.status.success(),
        "workflow.@ failed: {}",
        String::from_utf8_lossy(&run_dense.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&run_dense.stdout).trim(),
        "Ada=650:LOW"
    );
    let verify_dense = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            dense_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(verify_dense.status.success());
}

#[test]
fn mcp_bridge_enforces_fail_closed_allowlist_and_call_budget() {
    let td = tempfile::TempDir::new().unwrap();
    let manifest = td.path().join("tools.json");
    let mocks = td.path().join("mocks.json");
    std::fs::write(&manifest, sample_manifest()).unwrap();
    std::fs::write(&mocks, sample_mocks()).unwrap();

    // 1. Unauthorized tool call MUST abort fail-closed even when wrapped in `.unwrap_or(...)`!
    let evil_script = td.path().join("evil.iloc");
    std::fs::write(
        &evil_script,
        r#"
fn main() -> text {
  admin_delete_account("cust_42").unwrap_or("swallowed")
}
"#,
    )
    .unwrap();
    let evil_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "crm.get_customer",
            "--mock-tools",
            mocks.to_str().unwrap(),
            evil_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !evil_run.status.success(),
        "unlisted tool call MUST fail closed; stdout={}",
        String::from_utf8_lossy(&evil_run.stdout)
    );
    assert!(
        String::from_utf8_lossy(&evil_run.stderr).contains("denied by --allow-tool"),
        "expected allowlist denial diagnostic, got: {}",
        String::from_utf8_lossy(&evil_run.stderr)
    );

    // 2. Exceeding `--max-tool-calls 2` MUST abort fail-closed on the 3rd call!
    let loop_script = td.path().join("budget.iloc");
    std::fs::write(
        &loop_script,
        r#"
fn main() -> text {
  let a = orders_list_recent("c1", 1).unwrap_or("");
  let b = orders_list_recent("c2", 1).unwrap_or("");
  let c = orders_list_recent("c3", 1).unwrap_or("");
  format("{}|{}|{}", a, b, c)
}
"#,
    )
    .unwrap();
    let budget_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "orders.list_recent",
            "--max-tool-calls",
            "2",
            "--mock-tools",
            mocks.to_str().unwrap(),
            loop_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !budget_run.status.success(),
        "exceeding --max-tool-calls MUST fail closed"
    );
    assert!(
        String::from_utf8_lossy(&budget_run.stderr).contains("tool call budget exceeded"),
        "expected budget exceeded diagnostic, got: {}",
        String::from_utf8_lossy(&budget_run.stderr)
    );

    // 3. Receipt tampering or source tampering MUST fail `ilo receipt verify` fail-closed.
    let key_dir = tempfile::TempDir::new().unwrap();
    let key_path = key_dir.path().join("k.key");
    std::fs::write(
        &key_path,
        "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789\n",
    )
    .unwrap();
    let clean_script = td.path().join("clean.iloc");
    let clean_receipt = td.path().join("clean_receipt.json");
    std::fs::write(
        &clean_script,
        "fn main() -> text { orders_list_recent(\"c1\", 1).unwrap_or(\"\") }\n",
    )
    .unwrap();
    let ok_run = Command::new(ilo_bin())
        .args([
            "run",
            "--sandbox",
            "--mcp-manifest",
            manifest.to_str().unwrap(),
            "--allow-tool",
            "orders.list_recent",
            "--mock-tools",
            mocks.to_str().unwrap(),
            "--receipt",
            clean_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            clean_script.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ok_run.status.success());

    // Tamper source file after receipt minting -> verify MUST reject
    std::fs::write(
        &clean_script,
        "fn main() -> text { orders_list_recent(\"c2\", 1).unwrap_or(\"\") }\n",
    )
    .unwrap();
    let tamper_verify = Command::new(ilo_bin())
        .args([
            "receipt",
            "verify",
            clean_receipt.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !tamper_verify.status.success(),
        "tampered .iloc source MUST fail ilo receipt verify"
    );
}
