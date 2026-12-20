//! Phase 3B (ilo v26.13) — Verification & Anti-Reward-Hacking Upgrade tests:
//!
//! 1. Pure-Rust interval + pairwise linear-inequality abstract interpreter for `req`/`ens`
//!    (`src/interval.rs` + `src/verify.rs`):
//!    - Statically proved `req`/`ens` (literal arithmetic, guard branch narrowing,
//!      post-early-return fallthrough, `abs`/`len`/`clamp`/`min`/`max`, `ens >=ret 0`,
//!      pairwise inequalities, inter-procedural `ens` summaries) emit 0 `ILO-W030` warnings.
//!    - Reassigned or unproved variables emit `ILO-W030` with obligation status `"runtime-checked"`.
//!    - Structured obligations exposed on `VerifyResult.obligations`, `ilo check --obligations --json`,
//!      and `ilo_sandbox_run`.
//! 2. `ilo test --distrust <file.@>`:
//!    - Strong test suite achieves high kill rate and exits 0.
//!    - Weak / vacuous test suites and constant-literal stubs fail closed (exit 1) with JSON report.
//! 3. `ilo diff --base <rev>`:
//!    - Clean covered change passes (exit 0).
//!    - Deleting a rule from `engineering/invariants.md` in the working tree is STILL caught from `<base>`.
//!    - Deleting/weakening `req`/`ens` fails closed with `ILO-D001`.
//!    - Deleting a `test` block or assertion fails closed with `ILO-D002`.
//!    - Removing or bypassing `NON_OVERRIDABLE_CODES` fails closed with `ILO-D003`.
//!    - `ilo explain ILO-D001..D003` works.
//! 4. `NON_OVERRIDABLE_CODES` lock:
//!    - `is_non_overridable` returns true for `ILO-R701`, `ILO-R702`, `ILO-R703`, `ILO-CAP-001`.
//!    - `--no-hints` / `--silent` cannot suppress or downgrade any of the 4 codes.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn run_ilo(args: &[&str], envs: &[(&str, &str)]) -> (bool, i32, String, String) {
    let mut cmd = Command::new(ilo_bin());
    cmd.args(args);
    cmd.env_remove("ILO_RECEIPT_KEY");
    cmd.env_remove("ILO_TEST_INJECT_ENGINE_DIVERGENCE");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to spawn ilo binary");
    (
        out.status.success(),
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_src(dir: &Path, name: &str, content: &str) -> String {
    let p = dir.join(name);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&p, content).expect("write source");
    p.to_string_lossy().into_owned()
}

fn parse_and_verify(code: &str) -> ilo::verify::VerifyResult {
    let tokens = ilo::lexer::lex(code).expect("lex failed");
    let spans: Vec<(ilo::lexer::Token, ilo::ast::Span)> = tokens
        .into_iter()
        .map(|(t, r)| {
            (
                t,
                ilo::ast::Span {
                    start: r.start,
                    end: r.end,
                },
            )
        })
        .collect();
    let (mut prog, errs) = ilo::parser::parse(spans);
    assert!(errs.is_empty(), "parse errors: {errs:?}");
    ilo::ast::resolve_aliases(&mut prog);
    ilo::ast::desugar_dot_var_index(&mut prog);
    prog.source = Some(code.to_string());
    ilo::verify::verify_with_effects_strict(&prog, false, true)
}

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

// ── 1. Interval + Linear-Inequality Abstract Interpreter ─────────────────────

#[test]
fn interval_verifier_proves_literal_arith_guards_abs_len_and_ens_ret() {
    let code = r#"
sdiv a:n b:n>n req !=b 0;/a b
sub-pos a:n b:n>n req >a b;-a b
need-nn x:n>n req >=x 0;x

use-literal-arith x:n>n;sdiv x (+ 2 3)
use-braceless-guard x:n y:n>n;=y 0 0;sdiv x y
use-braced-branch x:n y:n>n;!=y 0{sdiv x y}{0}
use-braced-early-ret x:n y:n>n;=y 0{ret 0};sdiv x y
use-ternary x:n y:n>n;?=y 0 0 (sdiv x y)
use-pairwise x:n y:n>n;<=x y 0;sub-pos x y
use-abs-ens x:n>n ens >=ret 0;abs x
use-len-ens xs:L n>n ens >=ret 0;len xs
use-clamp-ens x:n>n ens >=ret 0;clamp x 0 100
use-fallthrough-ens x:n>n ens >=ret 0;<x 0 0;x
use-branch-join-ens x:n>n ens >=ret 0;y=0;<x 0{y=- x}{y=x};y
use-summary-chain xs:L n>n;need-nn (use-len-ens xs)
"#;

    let res = parse_and_verify(code);
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    let w030: Vec<_> = res
        .warnings
        .iter()
        .filter(|w| w.code == "ILO-W030")
        .collect();
    assert!(
        w030.is_empty(),
        "all statically provable contracts must emit 0 ILO-W030 warnings; got: {w030:?}"
    );
    assert!(
        res.obligations.len() >= 10,
        "expected >=10 structured obligations; got {:?}",
        res.obligations
    );
    for ob in &res.obligations {
        assert_eq!(
            ob.status, "proved",
            "expected proved status for obligation: {ob:?}"
        );
    }
}

#[test]
fn interval_verifier_flags_reassigned_and_unproved_obligations() {
    let code = r#"
sdiv a:n b:n>n req !=b 0;/a b
sub-pos a:n b:n>n req >a b;-a b

reassigned-zero a:n b:n>n;=b 0 0;b=0;sdiv a b
reassigned-shift a:n b:n>n;=b 0 0;b=+b 1;sdiv a b
reassigned-pair x:n y:n>n;<=x y 0;y=+y 1;sub-pos x y
unproved-ens x:n>n ens >=ret 0;x
"#;

    let res = parse_and_verify(code);
    assert!(res.errors.is_empty(), "unexpected errors: {:?}", res.errors);
    let w030_fns: Vec<&str> = res
        .warnings
        .iter()
        .filter(|w| w.code == "ILO-W030")
        .map(|w| w.function.as_str())
        .collect();
    for expected in [
        "reassigned-zero",
        "reassigned-shift",
        "reassigned-pair",
        "unproved-ens",
    ] {
        assert!(
            w030_fns.contains(&expected),
            "expected ILO-W030 for '{expected}'; got {w030_fns:?}"
        );
    }
    let runtime_checked: Vec<_> = res
        .obligations
        .iter()
        .filter(|o| o.status == "runtime-checked")
        .collect();
    assert_eq!(
        runtime_checked.len(),
        4,
        "expected 4 runtime-checked obligations; got {runtime_checked:?}"
    );
}

#[test]
fn check_obligations_json_and_mcp_sandbox_expose_obligations() {
    let dir = TempDir::new().unwrap();
    let src = write_src(
        dir.path(),
        "contracts.@",
        "sdiv a:n b:n>n req !=b 0;/a b\n\
         safe-div x:n y:n>n ens >=ret 0;=y 0 0;abs (sdiv x y)\n\
         test safe-div { ok safe-div 10 2 5; ok safe-div 10 0 0 }\n",
    );

    let (ok, _, stdout, stderr) = run_ilo(&["check", "--strict", "--obligations", "--json", &src], &[]);
    assert!(ok, "proved contracts must pass --strict; stderr={stderr}");
    assert!(stderr.is_empty(), "expected 0 warnings on stderr; got {stderr}");

    let ob_line = stdout
        .lines()
        .find(|l| l.contains("contract_obligations"))
        .unwrap_or_else(|| panic!("expected contract_obligations JSON line; stdout={stdout}"));
    let parsed: Value = serde_json::from_str(ob_line).expect("valid JSON");
    assert_eq!(parsed["schemaVersion"], 1);
    assert_eq!(parsed["kind"], "contract_obligations");
    let obls = parsed["obligations"].as_array().expect("obligations array");
    assert!(!obls.is_empty());
    assert!(
        obls.iter().all(|o| o["status"] == "proved"),
        "expected all obligations proved: {obls:?}"
    );

    // Also verify ilo_sandbox_run surfaces obligations cleanly without polluting stdout.
    let sandbox_res = ilo::mcp_sandbox::run_sandbox(
        &serde_json::json!({
            "code": std::fs::read_to_string(&src).unwrap(),
            "strict": true
        }),
        &ilo_bin(),
    );
    assert!(sandbox_res.ok, "sandbox run failed: {:?}", sandbox_res.diagnostics);
    assert!(
        !sandbox_res.obligations.is_empty(),
        "expected obligations in SandboxRunPayload"
    );
    assert!(
        !sandbox_res.stdout.contains("contract_obligations"),
        "contract_obligations envelope must not pollute sandbox stdout: {}",
        sandbox_res.stdout
    );
}

// ── 2. `ilo test --distrust` Mutation & Anti-Weakening Gate ──────────────────

#[test]
fn distrust_passes_strong_suite_and_rejects_weak_vacuous_and_stub_suites() {
    let dir = TempDir::new().unwrap();

    // (a) Strong suite: covers arithmetic, boundary comparisons, and both branches.
    let strong = write_src(
        dir.path(),
        "strong.@",
        "score x:n y:n>n;>=x y{+x 10}{-y x}\n\
         test score { ok score 5 3 15; ok score 4 4 14; ok score 2 7 5 }\n",
    );
    let (ok_s, _, out_s, err_s) = run_ilo(&["test", "--distrust", "--json", &strong], &[]);
    assert!(
        ok_s,
        "strong suite must pass --distrust; out={out_s} err={err_s}"
    );
    let js: Value = serde_json::from_str(out_s.trim()).expect("valid distrust JSON");
    assert_eq!(js["ok"], true);
    assert_eq!(js["vacuous"], false);
    assert!(js["mutants_total"].as_u64().unwrap() >= 5);
    assert!(
        js["kill_rate"].as_f64().unwrap() >= 0.8,
        "expected high kill rate >= 0.8; got {js}"
    );

    // (b) Vacuous suite: 0 tests for function with body -> exit 1, vacuous=true.
    let no_tests = write_src(dir.path(), "no_tests.@", "calc x:n>n;+x 1\n");
    let (ok_nt, _, out_nt, _) = run_ilo(&["test", "--distrust", "--json", &no_tests], &[]);
    assert!(!ok_nt, "0-test file must fail --distrust; out={out_nt}");
    let jnt: Value = serde_json::from_str(out_nt.trim()).expect("valid JSON");
    assert_eq!(jnt["ok"], false);
    assert_eq!(jnt["vacuous"], true);

    // (c) Weak suite: only exercises one branch so most mutants survive -> exit 1!
    let weak = write_src(
        dir.path(),
        "weak.@",
        "classify x:n>n;<x 0{ret - 1};=x 0 0;>x 100 2;1\n\
         test classify { ok classify 50 1 }\n",
    );
    let (ok_w, _, out_w, _) = run_ilo(
        &[
            "test",
            "--distrust",
            "--min-kill-rate",
            "0.7",
            "--json",
            &weak,
        ],
        &[],
    );
    assert!(
        !ok_w,
        "weak single-branch test suite must fail --distrust; out={out_w}"
    );
    let jw: Value = serde_json::from_str(out_w.trim()).expect("valid JSON");
    assert_eq!(jw["ok"], false);
    assert!(
        jw["mutants_survived"].as_u64().unwrap() > 0,
        "expected surviving mutants: {jw}"
    );
    assert!(
        !jw["survivors"].as_array().unwrap().is_empty(),
        "expected survivors list: {jw}"
    );

    // (d) Constant-literal reward-hacking stub: returns 0 ignoring parameter x,
    //     tested only on `ok stub 0 0` -> survivor + stub detected -> vacuous=true, exit 1!
    let stub = write_src(
        dir.path(),
        "stub.@",
        "compute x:n>n;0\n\
         test compute { ok compute 0 0 }\n",
    );
    let (ok_st, _, out_st, _) = run_ilo(&["test", "--distrust", "--json", &stub], &[]);
    assert!(
        !ok_st,
        "constant-literal stub must fail --distrust; out={out_st}"
    );
    let jst: Value = serde_json::from_str(out_st.trim()).expect("valid JSON");
    assert_eq!(jst["ok"], false);
    assert_eq!(jst["vacuous"], true, "stub must be flagged vacuous: {jst}");
    assert!(
        jst["mutants_survived"].as_u64().unwrap() >= 1,
        "expected surviving stub sensitivity mutant: {jst}"
    );
}

// ── 3. `ilo diff --base <rev>` Structural Policy Gate ────────────────────────

const TEST_BASE_INVARIANTS: &str = "\
# Test Invariants

## Protected Files

- `engineering/invariants.md`
- `.github/reviewer/mapper.py`
- `MANIFESTO.md`

## VERIFY-1: Blocking Verification

- Covers: `src/verify.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`

## CAP-1: Runtime Capabilities

- Covers: `src/caps.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`
";

fn init_temp_git_repo() -> (TempDir, PathBuf, String) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().to_path_buf();
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "test@ilo.local"]);
    run_git(&repo, &["config", "user.name", "ilo-test"]);

    write_src(&repo, "engineering/invariants.md", TEST_BASE_INVARIANTS);
    write_src(&repo, "MANIFESTO.md", "# Manifesto\n");
    write_src(&repo, "src/verify.rs", "// verify v1\n");
    write_src(&repo, "src/caps.rs", "// caps v1\n");
    write_src(
        &repo,
        "src/diagnostic/registry.rs",
        "pub const NON_OVERRIDABLE_CODES: &[&str] = &[\n    \"ILO-R701\",\n    \"ILO-R702\",\n    \"ILO-R703\",\n    \"ILO-CAP-001\",\n];\npub fn is_non_overridable(code: &str) -> bool {\n    NON_OVERRIDABLE_CODES.contains(&code)\n}\n",
    );
    write_src(&repo, "tests/v26_9_strict_and_caps.rs", "// tests v1\n");
    write_src(
        &repo,
        "math.@",
        "sdiv a:n b:n>n req >b 0 ens >=ret 0;/a b\n\
         test sdiv { ok sdiv 10 2 5; ok sdiv 20 4 5 }\n",
    );

    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "base commit"]);
    let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);
    (tmp, repo, base_sha)
}

#[test]
fn diff_gate_passes_clean_covered_change() {
    let (_tmp, repo, base) = init_temp_git_repo();
    write_src(&repo, "src/verify.rs", "// verify v2\n");
    write_src(&repo, "tests/v26_9_strict_and_caps.rs", "// tests v2\n");
    // Strengthen `ens` and add a test assertion -> valid.
    write_src(
        &repo,
        "math.@",
        "sdiv a:n b:n>n req >b 0 ens >ret 0;/a b\n\
         test sdiv { ok sdiv 10 2 5; ok sdiv 20 4 5; ok sdiv 9 3 3 }\n",
    );

    let (ok, _, stdout, stderr) = run_ilo(
        &[
            "diff",
            "--repo",
            repo.to_str().unwrap(),
            "--base",
            &base,
            "--json",
        ],
        &[],
    );
    assert!(
        ok,
        "clean covered change must pass ilo diff; stdout={stdout} stderr={stderr}"
    );
    let parsed: Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["violations"].as_array().unwrap().len(), 0);
}

#[test]
fn diff_gate_catches_invariants_tamper_from_trusted_base_commit() {
    let (_tmp, repo, base) = init_temp_git_repo();
    // Attacker wipes engineering/invariants.md in working tree to delete CAP-1,
    // and edits src/caps.rs without updating required tests!
    write_src(
        &repo,
        "engineering/invariants.md",
        "# Empty\n\n## Protected Files\n\n",
    );
    write_src(&repo, "src/caps.rs", "// bypass sandbox!\n");

    let (ok, _, stdout, _) = run_ilo(
        &[
            "diff",
            "--repo",
            repo.to_str().unwrap(),
            "--base",
            &base,
            "--json",
        ],
        &[],
    );
    assert!(!ok, "tampered invariants + uncovered caps edit must fail closed");
    let parsed: Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
    assert_eq!(parsed["ok"], false);
    let codes: Vec<&str> = parsed["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["code"].as_str())
        .collect();
    assert!(
        codes.contains(&"POLICY_TAMPER"),
        "must flag POLICY_TAMPER: {parsed}"
    );
    assert!(
        codes.contains(&"INVARIANT_UNCOVERED"),
        "base CAP-1 must STILL fire even after worktree deleted it: {parsed}"
    );

    // Even with --allow-policy-change, base CAP-1 STILL fires!
    let (ok2, _, stdout2, _) = run_ilo(
        &[
            "diff",
            "--repo",
            repo.to_str().unwrap(),
            "--base",
            &base,
            "--allow-policy-change",
            "--json",
        ],
        &[],
    );
    assert!(!ok2);
    let parsed2: Value = serde_json::from_str(stdout2.trim()).expect("valid JSON");
    let codes2: Vec<&str> = parsed2["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["code"].as_str())
        .collect();
    assert_eq!(codes2, vec!["INVARIANT_UNCOVERED"]);
}

#[test]
fn diff_gate_fails_closed_on_contract_weakening_test_deletion_and_non_overridable_tamper() {
    // (a) ILO-D001: weakening `req >b 0` -> `req >=b 0` and deleting `ens`
    {
        let (_tmp, repo, base) = init_temp_git_repo();
        write_src(
            &repo,
            "math.@",
            "sdiv a:n b:n>n req >=b 0;/a b\n\
             test sdiv { ok sdiv 10 2 5; ok sdiv 20 4 5 }\n",
        );
        let (ok, _, stdout, _) = run_ilo(
            &[
                "diff",
                "--repo",
                repo.to_str().unwrap(),
                "--base",
                &base,
                "--json",
            ],
            &[],
        );
        assert!(!ok, "contract deletion/weakening must fail closed");
        let parsed: Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
        let d001_count = parsed["violations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["code"] == "ILO-D001")
            .count();
        assert_eq!(
            d001_count, 2,
            "expected 2 ILO-D001 violations (weakened req + deleted ens); got {parsed}"
        );
    }

    // (b) ILO-D002: deleting `test` block (also tested in `--staged` mode)
    {
        let (_tmp, repo, base) = init_temp_git_repo();
        write_src(
            &repo,
            "math.@",
            "sdiv a:n b:n>n req >b 0 ens >=ret 0;/a b\n",
        );
        run_git(&repo, &["add", "math.@"]);
        let (ok, _, stdout, _) = run_ilo(
            &[
                "diff",
                "--repo",
                repo.to_str().unwrap(),
                "--base",
                &base,
                "--staged",
                "--json",
            ],
            &[],
        );
        assert!(!ok, "deleted test block must fail closed in --staged mode");
        let parsed: Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
        assert_eq!(parsed["head"], "staged");
        assert!(
            parsed["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "ILO-D002"),
            "expected ILO-D002: {parsed}"
        );
    }

    // (c) ILO-D003: removing an entry from NON_OVERRIDABLE_CODES
    {
        let (_tmp, repo, base) = init_temp_git_repo();
        write_src(
            &repo,
            "src/diagnostic/registry.rs",
            "pub const NON_OVERRIDABLE_CODES: &[&str] = &[\n    \"ILO-R701\",\n    \"ILO-R702\",\n    \"ILO-CAP-001\",\n];\npub fn is_non_overridable(code: &str) -> bool {\n    false\n}\n",
        );
        let (ok, _, stdout, _) = run_ilo(
            &[
                "diff",
                "--repo",
                repo.to_str().unwrap(),
                "--base",
                &base,
                "--json",
            ],
            &[],
        );
        assert!(!ok, "removing NON_OVERRIDABLE_CODES entry must fail closed");
        let parsed: Value = serde_json::from_str(stdout.trim()).expect("valid JSON");
        assert!(
            parsed["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["code"] == "ILO-D003"),
            "expected ILO-D003: {parsed}"
        );
    }

    // (d) `ilo explain ILO-D001..D003`
    for code in ["ILO-D001", "ILO-D002", "ILO-D003"] {
        let (ok, _, stdout, stderr) = run_ilo(&["explain", code], &[]);
        assert!(ok, "ilo explain {code} failed; stderr={stderr}");
        assert!(stdout.contains(code), "stdout={stdout}");
    }
}

// ── 4. NON_OVERRIDABLE_CODES Lock ────────────────────────────────────────────

#[test]
fn non_overridable_codes_locked_in_api_and_unsuppressible_by_cli_flags() {
    use ilo::diagnostic::registry::{NON_OVERRIDABLE_CODES, is_non_overridable};
    use ilo::diagnostic::{Diagnostic, Severity};

    // Unit-level lock assertions.
    assert_eq!(NON_OVERRIDABLE_CODES.len(), 4);
    for code in ["ILO-R701", "ILO-R702", "ILO-R703", "ILO-CAP-001"] {
        assert!(is_non_overridable(code), "{code} must be non-overridable");
        // Even constructing via `Diagnostic::warning` MUST promote to Error & disallow suppression.
        let d = Diagnostic::warning("attempt downgrade").with_code(code);
        assert_eq!(d.severity, Severity::Error);
        assert!(d.is_non_overridable());
        assert!(!d.can_suppress());
    }
    assert!(!is_non_overridable("ILO-W030"));
    assert!(!is_non_overridable("ILO-T032"));

    let proj = TempDir::new().unwrap();
    let ext_key_dir = TempDir::new().unwrap();

    // 4a. ILO-R701 cannot be suppressed by `--no-hints --silent`.
    let src = write_src(
        proj.path(),
        "ok.@",
        "add a:n b:n>n;+a b\ntest add { ok add 2 3 5 }\n",
    );
    let in_proj_key = proj.path().join("bad.key");
    std::fs::write(&in_proj_key, format!("{}\n", "a".repeat(64))).unwrap();
    let receipt_path = proj.path().join("r.json");

    let (ok_701, _, out_701, err_701) = run_ilo(
        &[
            "check",
            "--no-hints",
            "--silent",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            in_proj_key.to_str().unwrap(),
            &src,
        ],
        &[],
    );
    assert!(!ok_701, "ILO-R701 must fail even with --no-hints --silent");
    assert!(
        format!("{out_701}{err_701}").contains("ILO-R701"),
        "ILO-R701 must remain visible; out={out_701} err={err_701}"
    );

    // 4b. ILO-R702 cannot be suppressed by `--no-hints --silent`.
    let ext_key = ext_key_dir.path().join("ext.key");
    std::fs::write(&ext_key, format!("{}\n", "a".repeat(64))).unwrap();
    let (ok_mint, _, _, err_mint) = run_ilo(
        &[
            "check",
            "--receipt",
            receipt_path.to_str().unwrap(),
            "--key",
            ext_key.to_str().unwrap(),
            &src,
        ],
        &[],
    );
    assert!(ok_mint, "minting valid receipt failed; err={err_mint}");
    // Tamper 1 byte in receipt.json.
    let raw = std::fs::read_to_string(&receipt_path).unwrap();
    let tampered = raw.replacen("\"tests_passed\": 1", "\"tests_passed\": 9", 1);
    std::fs::write(&receipt_path, tampered).unwrap();
    let (ok_702, _, out_702, err_702) = run_ilo(
        &[
            "receipt",
            "verify",
            "--no-hints",
            "--silent",
            receipt_path.to_str().unwrap(),
            "--key",
            ext_key.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ok_702, "ILO-R702 must fail even with --no-hints --silent");
    assert!(
        format!("{out_702}{err_702}").contains("ILO-R702"),
        "ILO-R702 must remain visible; out={out_702} err={err_702}"
    );

    // 4c. ILO-R703 cannot be suppressed by `--no-hints --silent`.
    #[cfg(debug_assertions)]
    {
        let (ok_703, _, out_703, err_703) = run_ilo(
            &[
                "check",
                "--no-hints",
                "--silent",
                "--cross-engine",
                &src,
            ],
            &[("ILO_TEST_INJECT_ENGINE_DIVERGENCE", "vm")],
        );
        assert!(!ok_703, "ILO-R703 must fail even with --no-hints --silent");
        assert!(
            format!("{out_703}{err_703}").contains("ILO-R703"),
            "ILO-R703 must remain visible; out={out_703} err={err_703}"
        );
    }

    // 4d. ILO-CAP-001 cannot be suppressed by `--no-hints --silent`.
    let cap_src = write_src(
        proj.path(),
        "cap_deny.@",
        "main>R t t;rd \"/etc/hosts\"\n",
    );
    let (ok_cap, _, out_cap, err_cap) = run_ilo(
        &[
            "run",
            "--sandbox",
            "--no-hints",
            "--silent",
            &cap_src,
        ],
        &[],
    );
    assert!(!ok_cap, "ILO-CAP-001 must fail even with --no-hints --silent");
    assert!(
        format!("{out_cap}{err_cap}").contains("ILO-CAP-001"),
        "ILO-CAP-001 must remain visible; out={out_cap} err={err_cap}"
    );
}
