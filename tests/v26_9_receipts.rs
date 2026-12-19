//! Milestone 2 (ilo v26.9) — External-key HMAC verification receipts (Zero v0.13.0 pattern).
//!
//! Verifies:
//! 1. Valid `ilo check --strict --receipt` + `ilo receipt verify` round-trip.
//! 2. 1-byte tamper of source file fails `ilo receipt verify`.
//! 3. 1-byte tamper of `receipt.json` (`strict_mode`, `tests_passed`, `policy_digest`) fails.
//! 4. Wrong key fails `ilo receipt verify`.
//! 5. Key file inside project directory or git repo root is refused fail-closed (`ILO-R701`)
//!    on BOTH signing and verification.
//! 6. Auto-generation of `~/.ilo/receipt.key` with `0600` permissions when using default home key.
//! 7. Failing `ilo check --strict` never writes a receipt file.

use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn write_hex_key(dir: &TempDir, name: &str, byte_val: u8) -> PathBuf {
    let key_path = dir.path().join(name);
    let hex_key = hex::encode([byte_val; 32]);
    std::fs::write(&key_path, format!("{hex_key}\n")).unwrap();
    key_path
}

fn run_ilo(args: &[&str], envs: &[(&str, &str)]) -> (bool, String, String) {
    let mut cmd = Command::new(ilo_bin());
    cmd.args(args);
    cmd.env_remove("ILO_RECEIPT_KEY");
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
fn receipt_sign_and_verify_roundtrip_passes() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("math.@");
    std::fs::write(
        &src,
        "add a:n b:n>n;+a b\ntest add { ok add 2 3 5; ok add 10 20 30 }\n",
    )
    .unwrap();
    let receipt_path = proj.path().join("receipt.json");
    let key_path = write_hex_key(&key_dir, "external.key", 0xAB);

    let (ok_sign, _, stderr_sign) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--strict",
            "--sandbox",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_sign, "check --receipt must pass; stderr={stderr_sign}");
    assert!(receipt_path.is_file(), "receipt.json must be written");

    let receipt_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt_json["schema_version"], 1);
    assert_eq!(receipt_json["tests_passed"], 2);
    assert_eq!(receipt_json["strict_mode"], true);
    assert_eq!(
        receipt_json["engines_verified"],
        serde_json::json!(["interp"])
    );
    assert!(!receipt_json["source_sha256"].as_str().unwrap().is_empty());
    assert!(!receipt_json["artefact_sha256"].as_str().unwrap().is_empty());
    assert!(!receipt_json["tests_digest"].as_str().unwrap().is_empty());
    assert!(!receipt_json["policy_digest"].as_str().unwrap().is_empty());
    assert!(!receipt_json["hmac_sha256"].as_str().unwrap().is_empty());

    // Ensure raw key material NEVER leaks into receipt.json.
    let raw_key = std::fs::read_to_string(&key_path).unwrap();
    let raw_receipt = std::fs::read_to_string(&receipt_path).unwrap();
    assert!(
        !raw_receipt.contains(raw_key.trim()),
        "key must never appear in receipt.json"
    );

    // Verify succeeds with exit 0 and `{"ok": true, ...}`.
    let (ok_verify, stdout_v, stderr_v) = run_ilo(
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
        ok_verify,
        "receipt verify must succeed; stdout={stdout_v} stderr={stderr_v}"
    );
    let verified: serde_json::Value = serde_json::from_str(stdout_v.trim()).unwrap();
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["tests_passed"], 2);
    assert_eq!(verified["strict_mode"], true);
}

#[test]
fn receipt_fails_on_1_byte_source_tamper() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("app.@");
    std::fs::write(&src, "dbl x:n>n;*x 2\ntest dbl { ok dbl 4 8 }\n").unwrap();
    let receipt_path = proj.path().join("receipt.json");
    let key_path = write_hex_key(&key_dir, "k.key", 0x11);

    let (ok_sign, _, stderr) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--strict",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_sign, "sign failed: {stderr}");

    // Flip 1 byte in source (`*x 2` -> `*x 3`).
    std::fs::write(&src, "dbl x:n>n;*x 3\ntest dbl { ok dbl 4 8 }\n").unwrap();

    let (ok_verify, stdout_v, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--file",
            src.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_verify, "1-byte source tamper must fail verify");
    let parsed: serde_json::Value = serde_json::from_str(stdout_v.trim()).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["code"], "ILO-R702");
}

#[test]
fn receipt_fails_on_1_byte_receipt_json_tamper() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("app.@");
    std::fs::write(&src, "inc x:n>n;+x 1\ntest inc { ok inc 1 2 }\n").unwrap();
    let receipt_path = proj.path().join("receipt.json");
    let key_path = write_hex_key(&key_dir, "k.key", 0x22);

    let (ok_sign, _, stderr) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--strict",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_sign, "sign failed: {stderr}");

    let original: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();

    // Tamper 1: flip `strict_mode`
    let mut t1 = original.clone();
    t1["strict_mode"] = serde_json::json!(false);
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t1).unwrap()).unwrap();
    let (ok1, out1, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok1, "flipped strict_mode must fail verify");
    let p1: serde_json::Value = serde_json::from_str(out1.trim()).unwrap();
    assert_eq!(p1["ok"], false);
    assert_eq!(p1["code"], "ILO-R702");

    // Tamper 2: bump `tests_passed`
    let mut t2 = original.clone();
    t2["tests_passed"] = serde_json::json!(99);
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t2).unwrap()).unwrap();
    let (ok2, out2, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok2, "tampered tests_passed must fail verify");
    let p2: serde_json::Value = serde_json::from_str(out2.trim()).unwrap();
    assert_eq!(p2["ok"], false);

    // Tamper 3: flip 1 char in `policy_digest`
    let mut t3 = original.clone();
    let orig_pd = t3["policy_digest"].as_str().unwrap().to_string();
    let mut chars: Vec<char> = orig_pd.chars().collect();
    chars[0] = if chars[0] == 'a' { 'b' } else { 'a' };
    t3["policy_digest"] = serde_json::json!(chars.into_iter().collect::<String>());
    std::fs::write(&receipt_path, serde_json::to_string_pretty(&t3).unwrap()).unwrap();
    let (ok3, out3, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_path.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok3, "tampered policy_digest must fail verify");
    let p3: serde_json::Value = serde_json::from_str(out3.trim()).unwrap();
    assert_eq!(p3["ok"], false);
}

#[test]
fn receipt_fails_with_wrong_key() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    let src = proj.path().join("app.@");
    std::fs::write(&src, "id x:n>n;x\n").unwrap();
    let receipt_path = proj.path().join("receipt.json");
    let key_a = write_hex_key(&key_dir, "key_a.key", 0x33);
    let key_b = write_hex_key(&key_dir, "key_b.key", 0x44);

    let (ok_sign, _, stderr) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            key_a.to_str().unwrap(),
        ],
        &[],
    );
    assert!(ok_sign, "sign failed: {stderr}");

    let (ok_verify, stdout_v, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            key_b.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_verify, "wrong key must fail verify");
    let parsed: serde_json::Value = serde_json::from_str(stdout_v.trim()).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["code"], "ILO-R702");
}

#[test]
fn in_project_key_refused_fail_closed_on_sign_and_verify() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();

    // Mark proj as a simulated git repo with a subdir containing source.
    std::fs::create_dir(proj.path().join(".git")).unwrap();
    let sub = proj.path().join("src");
    std::fs::create_dir(&sub).unwrap();
    let src = sub.join("app.@");
    std::fs::write(&src, "id x:n>n;x\n").unwrap();
    let receipt_path = proj.path().join("receipt.json");

    // In-project key directly inside repo root (even though source is in src/).
    let bad_key = write_hex_key(&proj, "in_project.key", 0x55);

    // 1. Refuse on SIGN (via --key AND via $ILO_RECEIPT_KEY)
    let (ok_sign, _, stderr_sign) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            bad_key.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_sign, "in-project key must be refused on sign");
    assert!(
        stderr_sign.contains("ILO-R701"),
        "expected ILO-R701; stderr={stderr_sign}"
    );
    assert!(
        !receipt_path.exists(),
        "receipt must NOT be written when key is refused"
    );

    let (ok_sign_env, _, stderr_env) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
        ],
        &[("ILO_RECEIPT_KEY", bad_key.to_str().unwrap())],
    );
    assert!(
        !ok_sign_env,
        "in-project $ILO_RECEIPT_KEY must be refused on sign"
    );
    assert!(
        stderr_env.contains("ILO-R701"),
        "expected ILO-R701; stderr={stderr_env}"
    );

    // Now sign legitimately with an external key, then verify with in-project key -> MUST refuse with ILO-R701.
    let good_key = write_hex_key(&key_dir, "outside.key", 0x66);
    let (ok_good_sign, _, stderr_gs) = run_ilo(
        &[
            "check",
            src.to_str().unwrap(),
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            good_key.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        ok_good_sign,
        "external key sign must pass; stderr={stderr_gs}"
    );

    let (ok_verify_bad, stdout_vb, _) = run_ilo(
        &[
            "receipt",
            "verify",
            receipt_path.to_str().unwrap(),
            "--key",
            bad_key.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_verify_bad, "in-project key must be refused on verify");
    let parsed: serde_json::Value = serde_json::from_str(stdout_vb.trim()).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["code"], "ILO-R701");
}

#[test]
fn default_home_key_auto_generated_with_0600_perms_and_failed_check_writes_no_receipt() {
    let proj = TempDir::new().unwrap();
    let fake_home = TempDir::new().unwrap();

    // Failing strict check must NOT write receipt.
    let bad_src = proj.path().join("bad.@");
    std::fs::write(&bad_src, "f x:t>n;num x;42\n").unwrap();
    let bad_receipt = proj.path().join("bad_receipt.json");
    let (ok_bad, _, _) = run_ilo(
        &[
            "check",
            bad_src.to_str().unwrap(),
            "--strict",
            "--receipt",
            bad_receipt.to_str().unwrap(),
        ],
        &[("HOME", fake_home.path().to_str().unwrap())],
    );
    assert!(!ok_bad, "failing strict check must exit non-zero");
    assert!(
        !bad_receipt.exists(),
        "failing check must not write receipt"
    );

    // Passing check with isolated HOME auto-generates ~/.ilo/receipt.key with 0600 perms.
    let ok_src = proj.path().join("ok.@");
    std::fs::write(&ok_src, "sq x:n>n;*x x\ntest sq { ok sq 5 25 }\n").unwrap();
    let ok_receipt = proj.path().join("ok_receipt.json");
    let (ok_sign, _, stderr_sign) = run_ilo(
        &[
            "check",
            ok_src.to_str().unwrap(),
            "--strict",
            "--receipt",
            ok_receipt.to_str().unwrap(),
        ],
        &[("HOME", fake_home.path().to_str().unwrap())],
    );
    assert!(
        ok_sign,
        "default home key sign must succeed; stderr={stderr_sign}"
    );

    let generated_key = fake_home.path().join(".ilo").join("receipt.key");
    assert!(
        generated_key.is_file(),
        "default key must be auto-generated"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&generated_key)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "auto-generated receipt.key must have 0600 permissions"
        );
    }

    // Verify using the same auto-generated HOME key passes!
    let (ok_verify, stdout_v, stderr_v) = run_ilo(
        &["receipt", "verify", ok_receipt.to_str().unwrap()],
        &[("HOME", fake_home.path().to_str().unwrap())],
    );
    assert!(
        ok_verify,
        "verify with auto-generated HOME key must pass; stdout={stdout_v} stderr={stderr_v}"
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout_v.trim()).unwrap();
    assert_eq!(parsed["ok"], true);
}
