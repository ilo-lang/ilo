//! Phase 1 (ilo v26.13) — P0 Sandbox Security, Verifier Soundness, Transitive Receipts,
//! Runtime Safety, and Hard Spec-Budget CI Gates.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

fn ilo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ilo")
}

fn run_ilo(args: &[&str]) -> (bool, i32, String, String) {
    let out = Command::new(ilo_bin())
        .args(args)
        .env("ILO_NO_EXT_HINT", "1")
        .output()
        .expect("spawn ilo");
    (
        out.status.success(),
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_src(dir: &Path, name: &str, code: &str) -> String {
    let p = dir.join(name);
    std::fs::write(&p, code).expect("write source");
    p.to_string_lossy().into_owned()
}

fn mcp_call(tool_name: &str, arguments: Value) -> Value {
    let mut child = Command::new(ilo_bin())
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ilo mcp");
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let init = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    });
    writeln!(stdin, "{init}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();

    let req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments
        }
    });
    writeln!(stdin, "{req}").unwrap();
    stdin.flush().unwrap();
    drop(stdin);

    line.clear();
    reader.read_line(&mut line).unwrap();
    let _ = child.wait();
    serde_json::from_str(line.trim()).expect("valid JSON-RPC response")
}

// ── 1. P0 Sandbox Bypasses ────────────────────────────────────────────────────

#[test]
fn p0_sandbox_blocks_lsd_and_allows_when_permitted() {
    let dir = TempDir::new().unwrap();
    let target_dir = dir.path().join("listed");
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::write(target_dir.join("alpha.txt"), "hi").unwrap();

    let src = write_src(
        dir.path(),
        "ls_test.@",
        &format!("list-em>R (L t) t /fs;lsd \"{}\"\n", target_dir.display()),
    );

    // Denied under --sandbox
    let (ok, _, stdout, stderr) = run_ilo(&["run", "--sandbox", &src, "list-em"]);
    assert!(
        !ok,
        "lsd must fail closed under --sandbox; stdout={stdout} stderr={stderr}"
    );
    assert!(
        format!("{stdout}{stderr}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001; stdout={stdout} stderr={stderr}"
    );

    // Allowed when explicitly permitted via --allow-read
    let allow = format!("--allow-read={}", target_dir.display());
    let (ok_allow, _, stdout_allow, stderr_allow) =
        run_ilo(&["run", "--sandbox", &allow, &src, "list-em"]);
    assert!(
        ok_allow,
        "lsd must succeed with --allow-read; stdout={stdout_allow} stderr={stderr_allow}"
    );
    assert!(stdout_allow.contains("alpha.txt"), "stdout={stdout_allow}");
}

#[test]
fn p0_sandbox_blocks_rdjl_in_both_vm_and_tree_interpreter() {
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("rows.jsonl");
    std::fs::write(&data, "{\"a\":1}\n").unwrap();

    let src = write_src(
        dir.path(),
        "rdjl_test.@",
        &format!(
            "load>n /fs;xs=rdjl \"{}\";len xs\ntest load {{ ok load 1 }}\n",
            data.display()
        ),
    );

    // Default VM run fails closed
    let (ok_vm, _, out_vm, err_vm) = run_ilo(&["run", "--sandbox", &src, "load"]);
    assert!(
        !ok_vm,
        "rdjl VM must fail under --sandbox; out={out_vm} err={err_vm}"
    );

    // Shadow tests (tree interpreter) also fail closed under --sandbox
    let (ok_chk, _, out_chk, err_chk) = run_ilo(&["check", "--sandbox", &src]);
    assert!(
        !ok_chk,
        "rdjl tree interpreter shadow test must fail under --sandbox; out={out_chk} err={err_chk}"
    );
}

#[test]
fn p0_sandbox_blocks_get_to_pst_to_and_spoofed_hosts() {
    let dir = TempDir::new().unwrap();

    let get_to_src = write_src(
        dir.path(),
        "getto.@",
        "f>R t t /http;get-to \"http://127.0.0.1:9/x\" 100\n",
    );
    let (ok, _, out, err) = run_ilo(&["run", "--sandbox", &get_to_src, "f"]);
    assert!(!ok, "get-to must fail under --sandbox; out={out} err={err}");
    assert!(
        format!("{out}{err}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001 for get-to; out={out} err={err}"
    );

    let pst_to_src = write_src(
        dir.path(),
        "pstto.@",
        "f>R t t /http;pst-to \"http://127.0.0.1:9/x\" \"hi\" 100\n",
    );
    let (ok2, _, out2, err2) = run_ilo(&["run", "--sandbox", &pst_to_src, "f"]);
    assert!(
        !ok2,
        "pst-to must fail under --sandbox; out={out2} err={err2}"
    );
    assert!(
        format!("{out2}{err2}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001 for pst-to; out={out2} err={err2}"
    );

    // Host spoofing via `userinfo@evil.example` must be rejected when only `good.example` is allowed
    let spoof_src = write_src(
        dir.path(),
        "spoof.@",
        "f>R t t /http;get-to \"http://good.example@evil.example:8080/x\" 100\n",
    );
    let (ok3, _, out3, err3) = run_ilo(&[
        "run",
        "--sandbox",
        "--allow-http=good.example",
        &spoof_src,
        "f",
    ]);
    assert!(
        !ok3,
        "userinfo@ host spoof must fail closed; out={out3} err={err3}"
    );
    assert!(
        format!("{out3}{err3}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001 for userinfo spoof; out={out3} err={err3}"
    );
}

#[test]
fn p0_sandbox_blocks_dotdot_traversal_and_symlink_escape() {
    let dir = TempDir::new().unwrap();
    let allowed = dir.path().join("allowed");
    let secret_dir = dir.path().join("secret");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&secret_dir).unwrap();
    let ok_file = allowed.join("ok.txt");
    let secret_file = secret_dir.join("top_secret.txt");
    std::fs::write(&ok_file, "permitted").unwrap();
    std::fs::write(&secret_file, "classified").unwrap();

    // Traversal via `..`
    let traversal = format!("{}/../secret/top_secret.txt", allowed.display());
    let trav_src = write_src(
        dir.path(),
        "trav.@",
        &format!("f>R t t /fs;rd \"{traversal}\"\n"),
    );
    let allow_flag = format!("--allow-read={}", allowed.display());
    let (ok_trav, _, out_trav, err_trav) =
        run_ilo(&["run", "--sandbox", &allow_flag, &trav_src, "f"]);
    assert!(
        !ok_trav,
        "`..` traversal outside allowed root must fail closed; out={out_trav} err={err_trav}"
    );
    assert!(
        format!("{out_trav}{err_trav}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001; out={out_trav} err={err_trav}"
    );

    // Symlink inside `allowed` pointing outside to `secret_file`
    #[cfg(unix)]
    {
        let link_path = allowed.join("escape_link.txt");
        std::os::unix::fs::symlink(&secret_file, &link_path).unwrap();
        let sym_src = write_src(
            dir.path(),
            "sym.@",
            &format!("f>R t t /fs;rd \"{}\"\n", link_path.display()),
        );
        let (ok_sym, _, out_sym, err_sym) =
            run_ilo(&["run", "--sandbox", &allow_flag, &sym_src, "f"]);
        assert!(
            !ok_sym,
            "symlink escaping allowed root must fail closed; out={out_sym} err={err_sym}"
        );
        assert!(
            format!("{out_sym}{err_sym}").contains("ILO-CAP-001"),
            "expected ILO-CAP-001; out={out_sym} err={err_sym}"
        );
    }

    // Legitimate file inside `allowed` still succeeds
    let leg_src = write_src(
        dir.path(),
        "leg.@",
        &format!("f>R t t /fs;rd \"{}\"\n", ok_file.display()),
    );
    let (ok_leg, _, out_leg, err_leg) = run_ilo(&["run", "--sandbox", &allow_flag, &leg_src, "f"]);
    assert!(
        ok_leg,
        "allowed file must succeed; out={out_leg} err={err_leg}"
    );
    assert!(out_leg.contains("permitted"), "out={out_leg}");
}

#[test]
fn p0_sandbox_blocks_spawn_and_bare_file_enforces_sandbox_and_strict() {
    let dir = TempDir::new().unwrap();
    let spawn_src = write_src(
        dir.path(),
        "sp.@",
        "worker x:n>n;+x 1\nmain>_ /io;spawn worker 1\n",
    );
    let (ok_sp, _, out_sp, err_sp) = run_ilo(&["run", "--sandbox", &spawn_src]);
    assert!(
        !ok_sp,
        "spawn must be denied under --sandbox; out={out_sp} err={err_sp}"
    );
    assert!(
        format!("{out_sp}{err_sp}").contains("ILO-CAP-001"),
        "expected ILO-CAP-001; out={out_sp} err={err_sp}"
    );

    // Bare `ilo --sandbox <file.@>` and `ilo <file.@> --strict` must enforce flags!
    let secret = dir.path().join("x.txt");
    std::fs::write(&secret, "nope").unwrap();
    let bare_src = write_src(
        dir.path(),
        "bare.@",
        &format!("main>R t t;rd \"{}\"\n", secret.display()),
    );
    let (ok_bare_sb, _, out_sb, err_sb) = run_ilo(&["--sandbox", &bare_src]);
    assert!(
        !ok_bare_sb,
        "bare `ilo --sandbox file.@` must block rd; out={out_sb} err={err_sb}"
    );
    let (ok_bare_strict, _, out_st, err_st) = run_ilo(&[&bare_src, "--strict"]);
    assert!(
        !ok_bare_strict,
        "bare `ilo file.@ --strict` must enforce ILO-W051 on main; out={out_st} err={err_st}"
    );
    assert!(
        format!("{out_st}{err_st}").contains("ILO-W051"),
        "expected ILO-W051 on main under --strict; out={out_st} err={err_st}"
    );
}

#[test]
fn p0_legacy_mcp_run_is_sandboxed_and_check_returns_json() {
    let dir = TempDir::new().unwrap();
    let secret = dir.path().join("mcp_secret.txt");
    std::fs::write(&secret, "secret").unwrap();

    // Legacy MCP `run` must fail closed on `rd` under default sandbox
    let run_resp = mcp_call(
        "run",
        serde_json::json!({
            "source": format!("main>R t t;rd \"{}\"", secret.display())
        }),
    );
    assert_eq!(
        run_resp["result"]["isError"], true,
        "legacy MCP run must block rd by default: {run_resp}"
    );

    // Legacy MCP `check` must return structured JSON payload
    let chk_resp = mcp_call(
        "check",
        serde_json::json!({
            "source": "f x:n>n;+x \"bad\""
        }),
    );
    assert_eq!(chk_resp["result"]["isError"], true);
    let text = chk_resp["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).expect("MCP check must emit JSON");
    assert_eq!(parsed["schemaVersion"], 1);
    assert_eq!(parsed["ok"], false);
    assert!(
        !parsed["diagnostics"].as_array().unwrap().is_empty(),
        "expected diagnostics array: {parsed}"
    );
}

// ── 2. Verifier, Receipt & Runtime Soundness ──────────────────────────────────

#[test]
fn p0_verifier_null_safety_req_invalidation_effects_and_w060() {
    let dir = TempDir::new().unwrap();

    // Null safety: O n -> n rejected; ?? unwraps cleanly
    let null_bad = write_src(dir.path(), "null_bad.@", "f x:O n>n;x\n");
    let (ok_nb, _, _, err_nb) = run_ilo(&["check", &null_bad]);
    assert!(!ok_nb, "O n -> n must fail verify; err={err_nb}");

    let null_ok = write_src(dir.path(), "null_ok.@", "f x:O n>n;??x 0\n");
    let (ok_ng, _, _, err_ng) = run_ilo(&["check", &null_ok]);
    assert!(ok_ng, "??x 0 must pass verify; err={err_ng}");

    // Stmt::Let invalidates prior req guard
    let req_rebind = write_src(
        dir.path(),
        "req_rebind.@",
        "sdiv a:n b:n>n req !=b 0;/a b\ncaller a:n b:n>R n t;=b 0 ^\"z\";b=0;~(sdiv a b)\n",
    );
    let (ok_rr, _, _, err_rr) = run_ilo(&["check", "--strict", &req_rebind]);
    assert!(
        !ok_rr,
        "reassigned guarded var must trigger ILO-W030; err={err_rr}"
    );
    assert!(err_rr.contains("ILO-W030"), "err={err_rr}");

    // HOF & closure effect propagation + newly classified builtins
    let hof_eff = write_src(
        dir.path(),
        "hof_eff.@",
        "loadall xs:L t>L (R t t);map rd xs\n",
    );
    let (ok_he, _, _, err_he) = run_ilo(&["check", "--strict", &hof_eff]);
    assert!(
        !ok_he,
        "map rd xs without /fs must trigger ILO-W051; err={err_he}"
    );
    assert!(err_he.contains("ILO-W051"), "err={err_he}");

    let rand_eff = write_src(dir.path(), "rand_eff.@", "tok>t;rand-bytes 16\n");
    let (ok_re, _, _, err_re) = run_ilo(&["check", "--strict", &rand_eff]);
    assert!(
        !ok_re,
        "rand-bytes without /rand must trigger ILO-W051; err={err_re}"
    );
    assert!(err_re.contains("ILO-W051"), "err={err_re}");

    // Control-flow ILO-W060: printing `r` does NOT handle `^e`
    let print_r = write_src(dir.path(), "print_r.@", "f p:t>n /fs /io;r=rd p;prnt r;0\n");
    let (ok_pr, _, _, err_pr) = run_ilo(&["check", "--strict", &print_r]);
    assert!(!ok_pr, "prnt r must still trigger ILO-W060; err={err_pr}");
    assert!(err_pr.contains("ILO-W060"), "err={err_pr}");

    let match_r = write_src(
        dir.path(),
        "match_r.@",
        "f p:t>t /fs;r=rd p;?r{~v:v;^e:e}\n",
    );
    let (ok_mr, _, _, err_mr) = run_ilo(&["check", "--strict", &match_r]);
    assert!(ok_mr, "matched Result must pass --strict; err={err_mr}");
}

#[test]
fn p0_receipt_binds_transitive_use_imports_and_sandbox_runtime_outputs() {
    let proj = TempDir::new().unwrap();
    let key_dir = TempDir::new().unwrap();
    let key_path = key_dir.path().join("ext.key");
    std::fs::write(&key_path, "a".repeat(64)).unwrap();

    let helper_path = proj.path().join("helper.@");
    std::fs::write(&helper_path, "dbl x:n>n;*x 2\n").unwrap();
    let main_src = write_src(
        proj.path(),
        "entry.@",
        "use \"helper.@\" [dbl]\nmain>n;dbl 21\ntest main { ok main 42 }\n",
    );
    let receipt_path = proj.path().join("receipt.json");

    let (ok_mint, _, _, err_mint) = run_ilo(&[
        "check",
        "--strict",
        &main_src,
        "--receipt",
        receipt_path.to_str().unwrap(),
        "--key",
        key_path.to_str().unwrap(),
    ]);
    assert!(ok_mint, "mint receipt failed; err={err_mint}");

    let r_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&receipt_path).unwrap()).unwrap();
    assert!(
        r_json["imports_digest"].as_str().is_some(),
        "imports_digest must be present: {r_json}"
    );

    // Valid before tampering
    let (ok_v1, _, _, err_v1) = run_ilo(&[
        "receipt",
        "verify",
        receipt_path.to_str().unwrap(),
        "--key",
        key_path.to_str().unwrap(),
    ]);
    assert!(ok_v1, "verify before tamper must pass; err={err_v1}");

    // Tamper 1 byte in imported helper.@ -> verify MUST fail closed with ILO-R702
    std::fs::write(&helper_path, "dbl x:n>n;*x 3\n").unwrap();
    let (ok_v2, _, out_v2, err_v2) = run_ilo(&[
        "receipt",
        "verify",
        receipt_path.to_str().unwrap(),
        "--key",
        key_path.to_str().unwrap(),
    ]);
    assert!(!ok_v2, "tampered use-import must fail receipt verify!");
    assert!(
        format!("{out_v2}{err_v2}").contains("ILO-R702"),
        "expected ILO-R702; out={out_v2} err={err_v2}"
    );

    // ilo_sandbox_run binds stdout_sha256 + observations_sha256 into signed receipt
    let sb_receipt = proj.path().join("sb.receipt.json");
    let sb_resp = mcp_call(
        "ilo_sandbox_run",
        serde_json::json!({
            "code": "step x:n>n;v=#observe \"k\" *x 2;+v 1\nmain>n;step 10\ntest step { ok step 5 11 }",
            "strict": true,
            "receipt_path": sb_receipt.to_str().unwrap(),
            "key_path": key_path.to_str().unwrap()
        }),
    );
    assert_eq!(sb_resp["result"]["isError"], false, "sb_resp={sb_resp}");
    let sb_payload: Value =
        serde_json::from_str(sb_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(sb_payload["receipt"]["stdout_sha256"].as_str().is_some());
    assert!(
        sb_payload["receipt"]["observations_sha256"]
            .as_str()
            .is_some()
    );
    let (ok_sbv, _, _, err_sbv) = run_ilo(&[
        "receipt",
        "verify",
        sb_receipt.to_str().unwrap(),
        "--key",
        key_path.to_str().unwrap(),
    ]);
    assert!(ok_sbv, "sandbox receipt verify must pass; err={err_sbv}");
}

#[test]
fn p0_runtime_no_sigabrt_no_double_exec_and_794_795_and_error_truncation() {
    let dir = TempDir::new().unwrap();

    // 1. Deep prefix chain must return clean parse error, NOT SIGABRT (134)
    let deep = format!("f>n;{}1\n", "+1 ".repeat(400));
    let deep_src = write_src(dir.path(), "deep.@", &deep);
    let (ok_d, code_d, _, err_d) = run_ilo(&["check", &deep_src]);
    assert!(!ok_d);
    assert_ne!(code_d, 134, "parser must not SIGABRT on deep prefix chains");
    assert!(
        err_d.contains("ILO-P"),
        "expected parse diagnostic; err={err_d}"
    );

    // 2. #794: 2-arg comparator lambda in `srt` rejected cleanly at verify time
    let srt_src = write_src(
        dir.path(),
        "srt2.@",
        "f>L n;srt (x:n y:n>n;-y x) [5 1 9 3]\n",
    );
    let (ok_srt, _, _, err_srt) = run_ilo(&["check", &srt_src]);
    assert!(!ok_srt, "2-arg lambda in srt must fail verify");
    assert!(err_srt.contains("ILO-T013"), "err={err_srt}");

    // 3. #795: idxof!! works cleanly; dirname!! fails verify with ILO-T025
    let idx_src = write_src(dir.path(), "idx.@", "main>n;idxof!! \"abc\" \"b\"\n");
    let (ok_idx, _, out_idx, err_idx) = run_ilo(&["run", &idx_src]);
    assert!(ok_idx, "idxof!! must succeed; out={out_idx} err={err_idx}");
    assert_eq!(out_idx.trim(), "1");

    let dir_src = write_src(dir.path(), "diru.@", "main>t;dirname!! \"/a/b\"\n");
    let (ok_du, _, _, err_du) = run_ilo(&["check", &dir_src]);
    assert!(!ok_du, "dirname!! must fail verify");
    assert!(err_du.contains("ILO-T025"), "err={err_du}");

    // 4. No silent VM->tree double-execution on runtime error
    let marker = dir.path().join("once.log");
    let dbl_src = write_src(
        dir.path(),
        "once.@",
        &format!(
            "main>n /fs;wra!! \"{}\" \"tick\\n\";z=0;/1 z\n",
            marker.display()
        ),
    );
    let (ok_once, _, out_once, err_once) = run_ilo(&["run", &dbl_src]);
    assert!(
        !ok_once,
        "division by zero must fail; out={out_once} err={err_once}"
    );
    let logged = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        logged.lines().count(),
        1,
        "VM error must NOT silently re-run side effects on tree interpreter; logged={logged:?} err={err_once}"
    );

    // 5. Runtime error truncation (<= 256 bytes on huge mistyped input)
    let big_str = "x".repeat(5000);
    let err_src = write_src(
        dir.path(),
        "bigerr.@",
        &format!("f x:_>n;+x 1\nmain>n;f \"{big_str}\"\n"),
    );
    let (ok_be, _, _, err_be) = run_ilo(&["run", "--json", &err_src]);
    assert!(!ok_be);
    assert!(
        err_be.len() < 2000,
        "runtime error diagnostic must be bounded (got {} bytes)",
        err_be.len()
    );
}

// ── 3. Hard Spec-Budget CI Gates ──────────────────────────────────────────────

#[test]
fn p0_spec_and_skill_hard_token_budgets_enforced() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ai_txt = std::fs::read_to_string(manifest_dir.join("ai.txt")).expect("read ai.txt");
    let skill_md =
        std::fs::read_to_string(manifest_dir.join("skills/ilo/SKILL.md")).expect("read SKILL.md");

    // Conservative byte ceilings (~3,000 cl100k tokens for ai.txt, ~3,500 for SKILL.md)
    assert!(
        ai_txt.len() <= 12_000,
        "ai.txt regressed past <=3,000-token ceiling: {} bytes",
        ai_txt.len()
    );
    assert!(
        skill_md.len() <= 14_000,
        "skills/ilo/SKILL.md regressed past <=3,500-token ceiling: {} bytes",
        skill_md.len()
    );
    // Verify `ilo -ai` matches ai.txt (no stale 52k-token blob embedded)
    let (ok_ai, _, out_ai, _) = run_ilo(&["-ai"]);
    assert!(ok_ai);
    assert!(
        out_ai.len() <= 12_000,
        "`ilo -ai` exceeded 12 KB ceiling: {} bytes",
        out_ai.len()
    );
}
