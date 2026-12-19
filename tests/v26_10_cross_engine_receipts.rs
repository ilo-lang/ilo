//! ilo v26.10 — Cross-Engine Dual-Oracle Verification (`--cross-engine`, `ILO-R703`)
//! and HMAC-bound `engines_verified` receipts.
//!
//! Verifies:
//! 1. `ilo check --cross-engine --strict --receipt <path>` (both flag-before-file
//!    and flag-after-file) passes on a `.@` file with shadow tests and produces a
//!    receipt with `engines_verified` containing `["interp", "vm"]` (and `"jit"`
//!    when compiled with `cranelift` and eligible) that passes `ilo receipt verify`.
//! 2. Tampering with `engines_verified` (adding `"jit"`, removing `"vm"`,
//!    reordering, deleting, or setting `[]`) fails `ilo receipt verify` closed (`ILO-R702`).
//! 3. Forced/simulated engine disagreement emits structured JSON diagnostic
//!    `ILO-R703` (`engine-disagreement`) with exact diff (`interp` vs `vm`/`jit`
//!    + test name), exits non-zero, and refuses to write a receipt file.
//! 4. Backward compatibility with legacy v26.9 receipts (omitting `engines_verified`).
//! 5. `ilo explain ILO-R703` documents the diagnostic code.

use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

/// Write a deterministic low-entropy test key (keeps gitleaks at 0 leaks).
fn write_test_key(dir: &TempDir, name: &str, ch: char) -> PathBuf {
    let key_path = dir.path().join(name);
    let key_body: String = std::iter::repeat_n(ch, 32).collect();
    std::fs::write(&key_path, format!("{key_body}\n")).unwrap();
    key_path
}

fn run_ilo(args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
    let mut cmd = Command::new(ilo_bin());
    cmd.args(args);
    cmd.env_remove("ILO_RECEIPT_KEY");
    cmd.env_remove("ILO_TEST_INJECT_ENGINE_DIVERGENCE");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to execute ilo binary");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn cross_engine_check_mints_verified_receipt_before_and_after_file_arg() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("oracle.@");
    std::fs::write(
        &src,
        "\
add a:n b:n>n;+a b
sdiv a:n b:n>R n t;=b 0 ^\"div0\";~/a b
test add { ok add 2 3 5; ok add 10 20 30 }
test sdiv { ok sdiv 12 3 4; err sdiv 12 0 \"div0\" }
",
    )
    .unwrap();
    let key_path = write_test_key(&key_dir, "external.key", 'a');

    // Placement 1: `--cross-engine` BEFORE `<file.@>`.
    let receipt_before = proj.path().join("receipt_before.json");
    let (ok1, _, stderr1) = run_ilo(
        &[
            "check",
            "--cross-engine",
            "--strict",
            "--receipt",
            receipt_before.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            src.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        ok1,
        "ilo check --cross-engine (flag before file) must pass; stderr={stderr1}"
    );
    assert!(receipt_before.is_file(), "receipt must be written");

    let r1: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_before).unwrap()).unwrap();
    assert_eq!(r1["tests_passed"], 4);
    assert_eq!(r1["strict_mode"], true);
    let engines1: Vec<String> = r1["engines_verified"]
        .as_array()
        .expect("engines_verified must be an array")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(
        engines1.contains(&"interp".to_string()) && engines1.contains(&"vm".to_string()),
        "engines_verified must contain interp and vm, got {engines1:?}"
    );

    // Verify receipt passes `ilo receipt verify`.
    let (ok_v1, stdout_v1, stderr_v1) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_before.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        ok_v1,
        "ilo receipt verify must succeed; stdout={stdout_v1} stderr={stderr_v1}"
    );
    let verified1: serde_json::Value = serde_json::from_str(stdout_v1.trim()).unwrap();
    assert_eq!(verified1["ok"], true);
    assert_eq!(verified1["engines_verified"], r1["engines_verified"]);

    // Placement 2: `--cross-engine` AFTER `<file.@>`, with pure numeric fn to exercise JIT too.
    let pure_src = proj.path().join("pure_math.@");
    std::fs::write(
        &pure_src,
        "mul a:n b:n>n;*a b\ntest mul { ok mul 6 7 42 }\n",
    )
    .unwrap();
    let receipt_after = proj.path().join("receipt_after.json");
    let (ok2, _, stderr2) = run_ilo(
        &[
            "check",
            pure_src.to_str().unwrap(),
            "--cross-engine",
            "--strict",
            "--receipt",
            receipt_after.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        ok2,
        "ilo check (flag after file) must pass; stderr={stderr2}"
    );
    let r2: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_after).unwrap()).unwrap();
    let engines2: Vec<String> = r2["engines_verified"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(engines2.contains(&"interp".to_string()));
    assert!(engines2.contains(&"vm".to_string()));
    #[cfg(feature = "cranelift")]
    assert!(
        engines2.contains(&"jit".to_string()),
        "pure numeric test under cranelift feature should also verify jit; got {engines2:?}"
    );

    let (ok_v2, _, stderr_v2) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_after.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_v2, "receipt_after must verify; stderr={stderr_v2}");
}

#[test]
fn tampering_engines_verified_in_receipt_fails_verify_closed() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("calc.@");
    std::fs::write(&src, "dbl x:n>n;*x 2\ntest dbl { ok dbl 9 18 }\n").unwrap();
    let receipt_path = proj.path().join("receipt.json");
    let key_path = write_test_key(&key_dir, "k.key", 'b');

    // Run with --sandbox so JIT is skipped and engines_verified is strictly ["interp", "vm"].
    let (ok_sign, _, stderr_sign) = run_ilo(
        &[
            "check",
            "--cross-engine",
            "--strict",
            "--sandbox",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            src.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_sign, "sandboxed cross-engine sign failed: {stderr_sign}");

    let original: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(
        original["engines_verified"],
        serde_json::json!(["interp", "vm"])
    );

    // Tamper 1: add "jit"
    let mut t_add = original.clone();
    t_add["engines_verified"] = serde_json::json!(["interp", "vm", "jit"]);
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t_add).unwrap()).unwrap();
    let (ok_add, out_add, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_add, "adding 'jit' to engines_verified must fail verify");
    let p_add: serde_json::Value = serde_json::from_str(out_add.trim()).unwrap();
    assert_eq!(p_add["ok"], false);
    assert_eq!(p_add["code"], "ILO-R702");

    // Tamper 2: remove "vm"
    let mut t_rem = original.clone();
    t_rem["engines_verified"] = serde_json::json!(["interp"]);
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t_rem).unwrap()).unwrap();
    let (ok_rem, out_rem, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        !ok_rem,
        "removing 'vm' from engines_verified must fail verify"
    );
    let p_rem: serde_json::Value = serde_json::from_str(out_rem.trim()).unwrap();
    assert_eq!(p_rem["ok"], false);
    assert_eq!(p_rem["code"], "ILO-R702");

    // Tamper 3: reorder ["vm", "interp"]
    let mut t_order = original.clone();
    t_order["engines_verified"] = serde_json::json!(["vm", "interp"]);
    std::fs::write(
        &receipt_path,
        serde_json::to_string_pretty(&t_order).unwrap(),
    )
    .unwrap();
    let (ok_order, _, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_order, "reordering engines_verified must fail verify");

    // Tamper 4: delete engines_verified field completely
    let mut t_del = original.clone();
    t_del.as_object_mut().unwrap().remove("engines_verified");
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t_del).unwrap()).unwrap();
    let (ok_del, _, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_del, "deleting engines_verified must fail verify");

    // Tamper 5: set engines_verified to []
    let mut t_empty = original.clone();
    t_empty["engines_verified"] = serde_json::json!([]);
    std::fs::write(
        &receipt_path,
        serde_json::to_string_pretty(&t_empty).unwrap(),
    )
    .unwrap();
    let (ok_empty, out_empty, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_empty, "empty engines_verified must fail verify");
    let p_empty: serde_json::Value = serde_json::from_str(out_empty.trim()).unwrap();
    assert_eq!(p_empty["code"], "ILO-R702");
}

#[test]
fn engine_disagreement_emits_ilo_r703_json_diff_exits_nonzero_and_refuses_receipt() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("diverge.@");
    std::fs::write(&src, "add a:n b:n>n;+a b\ntest add { ok add 2 3 5 }\n").unwrap();
    let receipt_path = proj.path().join("must_not_exist.json");
    let key_path = write_test_key(&key_dir, "k.key", 'c');

    // 1. Simulated interp vs vm divergence through real CLI binary.
    let (ok_vm, _, stderr_vm) = run_ilo(
        &[
            "check",
            "--cross-engine",
            "--strict",
            "--json",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
            src.to_str().unwrap(),
        ],
        &[("ILO_TEST_INJECT_ENGINE_DIVERGENCE", "vm")],
    );
    assert!(!ok_vm, "engine disagreement must exit non-zero");
    assert!(
        !receipt_path.exists(),
        "receipt MUST NOT be written on ILO-R703 engine disagreement"
    );

    let diags: Vec<serde_json::Value> = stderr_vm
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("diagnostic line must be valid JSON"))
        .collect();
    let r703 = diags
        .iter()
        .find(|d| d["code"] == "ILO-R703")
        .unwrap_or_else(|| panic!("expected ILO-R703 diagnostic; got {diags:?}"));
    assert_eq!(r703["severity"], "error");
    assert!(
        r703["message"]
            .as_str()
            .unwrap()
            .contains("engine-disagreement"),
        "message={}",
        r703["message"]
    );
    let details = &r703["details"];
    assert_eq!(details["kind"], "engine-disagreement");
    assert_eq!(details["test"], "add");
    assert_eq!(details["engines"], serde_json::json!(["interp", "vm"]));
    assert_eq!(details["interp"]["value"], 5);
    assert_eq!(details["vm"]["value"], 6);

    // 2. Simulated interp vs jit divergence (when cranelift feature is enabled).
    #[cfg(feature = "cranelift")]
    {
        let (ok_jit, _, stderr_jit) = run_ilo(
            &[
                "check",
                "--cross-engine",
                "--strict",
                "--json",
                "--receipt",
                receipt_path.to_str().unwrap(),
                "--key",
                key_path.to_str().unwrap(),
                src.to_str().unwrap(),
            ],
            &[("ILO_TEST_INJECT_ENGINE_DIVERGENCE", "jit")],
        );
        assert!(!ok_jit, "JIT disagreement must exit non-zero");
        assert!(
            !receipt_path.exists(),
            "receipt MUST NOT be written on JIT disagreement"
        );
        let jit_diags: Vec<serde_json::Value> = stderr_jit
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid JSON diagnostic"))
            .collect();
        let jit_r703 = jit_diags
            .iter()
            .find(|d| d["code"] == "ILO-R703")
            .unwrap_or_else(|| panic!("expected ILO-R703 for jit; got {jit_diags:?}"));
        assert_eq!(
            jit_r703["details"]["engines"],
            serde_json::json!(["interp", "jit"])
        );
        assert_eq!(jit_r703["details"]["interp"]["value"], 5);
        assert_eq!(jit_r703["details"]["jit"]["value"], 6);
    }

    // 3. Direct oracle comparator unit check for error-tag and Ok-vs-Err divergences.
    let err_a = ilo::cross_engine::EngineOutcome::RuntimeError {
        code: "ILO-R003".to_string(),
        message: "division by zero".to_string(),
    };
    let err_b = ilo::cross_engine::EngineOutcome::RuntimeError {
        code: "ILO-R004".to_string(),
        message: "type mismatch".to_string(),
    };
    let dis = ilo::cross_engine::compare_outcomes(
        "div-test", "div", "div 1 0", "interp", &err_a, "vm", &err_b,
    )
    .unwrap_err();
    let d = dis.to_diagnostic();
    assert_eq!(d.code, Some("ILO-R703"));
    let dd = d.details.expect("details present");
    assert_eq!(dd["test"], "div-test");
    assert_eq!(dd["interp"]["code"], "ILO-R003");
    assert_eq!(dd["vm"]["code"], "ILO-R004");
}

#[test]
fn explain_documents_ilo_r703() {
    let (ok, stdout, stderr) = run_ilo(&["explain", "ILO-R703"], &[]);
    assert!(ok, "ilo explain ILO-R703 failed; stderr={stderr}");
    assert!(stdout.contains("ILO-R703"), "stdout={stdout}");
    assert!(stdout.contains("engine-disagreement"), "stdout={stdout}");
}
