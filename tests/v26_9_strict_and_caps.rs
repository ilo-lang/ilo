//! Milestone 1 (ilo v26.9) — Blocking verification (`--strict` on ILO-W030,
//! ILO-W051, ILO-W060) and fail-closed runtime capability + step-budget enforcement
//! (`--sandbox`, `--allow-fs`, `--allow-env`, `--allow-http`, `--allow-net`,
//! `--allow-io`, `--max-steps`).

use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn run_ilo(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(ilo_bin())
        .args(args)
        .output()
        .expect("failed to execute ilo binary");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_src(dir: &TempDir, name: &str, src: &str) -> String {
    let p = dir.path().join(name);
    std::fs::write(&p, src).expect("write test source");
    p.to_string_lossy().into_owned()
}

// ── 1. ILO-W030: req / ens contracts under --strict ──────────────────────────

#[test]
fn strict_blocks_unguarded_req_precondition_and_passes_when_guarded() {
    let dir = TempDir::new().unwrap();
    let bad = write_src(
        &dir,
        "req_bad.@",
        "sdiv a:n b:n>n req b!=0;/a b\ncaller x:n y:n>n;sdiv x y\n",
    );

    // Normal `ilo check` emits ILO-W030 warning and exits 0.
    let (ok, _, stderr) = run_ilo(&["check", &bad]);
    assert!(ok, "non-strict check should exit 0; stderr={stderr}");
    assert!(
        stderr.contains("ILO-W030"),
        "expected ILO-W030; stderr={stderr}"
    );

    // `ilo check --strict` fails closed.
    let (ok_strict, _, stderr_strict) = run_ilo(&["check", "--strict", &bad]);
    assert!(
        !ok_strict,
        "check --strict must fail on ILO-W030; stderr={stderr_strict}"
    );
    assert!(stderr_strict.contains("ILO-W030"), "stderr={stderr_strict}");

    // `ilo run --strict` also fails closed BEFORE running.
    let (ok_run, _, stderr_run) = run_ilo(&["run", "--strict", &bad, "caller", "10", "2"]);
    assert!(
        !ok_run,
        "run --strict must fail closed on ILO-W030; stderr={stderr_run}"
    );
    assert!(stderr_run.contains("ILO-W030"), "stderr={stderr_run}");

    // Guarded caller satisfies `req b!=0` even with a different variable name `y`.
    let good = write_src(
        &dir,
        "req_good.@",
        "sdiv a:n b:n>n req b!=0;/a b\ncaller x:n y:n>n;=y 0 0;sdiv x y\n",
    );
    let (ok_good, _, stderr_good) = run_ilo(&["check", "--strict", &good]);
    assert!(
        ok_good,
        "guarded caller must pass --strict; stderr={stderr_good}"
    );

    let (ok_run_good, stdout_good, stderr_run_good) =
        run_ilo(&["run", "--strict", &good, "caller", "10", "2"]);
    assert!(
        ok_run_good,
        "guarded caller must run under --strict; stderr={stderr_run_good}"
    );
    assert_eq!(stdout_good.trim(), "5");
}

#[test]
fn strict_blocks_violated_ens_postcondition_and_passes_when_satisfied() {
    let dir = TempDir::new().unwrap();
    let bad = write_src(&dir, "ens_bad.@", "bad-abs x:n>n ens result>=0;-1\n");

    let (ok_strict, _, stderr_strict) = run_ilo(&["check", "--strict", &bad]);
    assert!(
        !ok_strict,
        "check --strict must fail on violated ens; stderr={stderr_strict}"
    );
    assert!(stderr_strict.contains("ILO-W030"), "stderr={stderr_strict}");

    let good = write_src(&dir, "ens_good.@", "good-abs x:n>n ens result>=0;abs x\n");
    let (ok_good, _, stderr_good) = run_ilo(&["check", "--strict", &good]);
    assert!(
        ok_good,
        "abs x satisfies ens result>=0; stderr={stderr_good}"
    );
}

// ── 2. ILO-W051: undeclared effect sigils under --strict ─────────────────────

#[test]
fn strict_blocks_undeclared_effect_sigil_and_passes_when_declared() {
    let dir = TempDir::new().unwrap();
    let bad_fs = write_src(&dir, "eff_bad.@", "load p:t>R t t;rd p\n");

    let (ok_relaxed, _, stderr_relaxed) = run_ilo(&["check", &bad_fs]);
    assert!(
        ok_relaxed,
        "non-strict check should exit 0; stderr={stderr_relaxed}"
    );
    assert!(
        stderr_relaxed.contains("ILO-W051"),
        "expected ILO-W051; stderr={stderr_relaxed}"
    );

    let (ok_strict, _, stderr_strict) = run_ilo(&["check", "--strict", &bad_fs]);
    assert!(
        !ok_strict,
        "check --strict must fail on ILO-W051; stderr={stderr_strict}"
    );
    assert!(stderr_strict.contains("ILO-W051"), "stderr={stderr_strict}");

    let (ok_run, _, stderr_run) = run_ilo(&["run", "--strict", &bad_fs, "load", "/nonexistent"]);
    assert!(
        !ok_run,
        "run --strict must fail on ILO-W051; stderr={stderr_run}"
    );
    assert!(stderr_run.contains("ILO-W051"), "stderr={stderr_run}");

    // Declaring `/fs` resolves ILO-W051.
    let good_fs = write_src(&dir, "eff_good.@", "load p:t>R t t /fs;rd p\n");
    let (ok_good, _, stderr_good) = run_ilo(&["check", "--strict", &good_fs]);
    assert!(
        ok_good,
        "declared /fs must pass --strict; stderr={stderr_good}"
    );
}

// ── 3. ILO-W060: compile-time unhandled Result (R) error check ───────────────

#[test]
fn strict_blocks_unhandled_result_discard_and_ignored_binding() {
    let dir = TempDir::new().unwrap();

    // Case A: bare Result expression discarded at non-tail position.
    let discard_expr = write_src(&dir, "r_discard.@", "f x:t>n;num x;42\n");
    let (ok_relaxed, _, stderr_relaxed) = run_ilo(&["check", &discard_expr]);
    assert!(
        ok_relaxed,
        "non-strict check exits 0; stderr={stderr_relaxed}"
    );
    assert!(
        stderr_relaxed.contains("ILO-W060"),
        "expected ILO-W060; stderr={stderr_relaxed}"
    );

    let (ok_strict, _, stderr_strict) = run_ilo(&["check", "--strict", &discard_expr]);
    assert!(
        !ok_strict,
        "check --strict must fail on discarded R; stderr={stderr_strict}"
    );
    assert!(stderr_strict.contains("ILO-W060"), "stderr={stderr_strict}");

    let (ok_run, _, stderr_run) = run_ilo(&["run", "--strict", &discard_expr, "f", "12"]);
    assert!(
        !ok_run,
        "run --strict must fail on discarded R; stderr={stderr_run}"
    );
    assert!(stderr_run.contains("ILO-W060"), "stderr={stderr_run}");

    // Case B: Result bound to a local variable that is never handled or returned.
    let ignored_let = write_src(&dir, "r_let.@", "f x:t>n;parsed=num x;42\n");
    let (ok_let, _, stderr_let) = run_ilo(&["check", "--strict", &ignored_let]);
    assert!(
        !ok_let,
        "check --strict must fail on ignored R binding; stderr={stderr_let}"
    );
    assert!(stderr_let.contains("ILO-W060"), "stderr={stderr_let}");

    // Case C: Result discarded via `_ = ...`.
    let underscore_let = write_src(&dir, "r_under.@", "f x:t>n;_=num x;42\n");
    let (ok_under, _, stderr_under) = run_ilo(&["check", "--strict", &underscore_let]);
    assert!(
        !ok_under,
        "check --strict must fail on `_ = num x`; stderr={stderr_under}"
    );
    assert!(stderr_under.contains("ILO-W060"), "stderr={stderr_under}");

    // Fixed with `?{^e:...}` match -> passes --strict.
    let handled_match = write_src(
        &dir,
        "r_match.@",
        "f x:t>n;parsed=num x;?parsed{~v:v;^_:0}\n",
    );
    let (ok_m, _, stderr_m) = run_ilo(&["check", "--strict", &handled_match]);
    assert!(ok_m, "matched Result must pass --strict; stderr={stderr_m}");

    // Fixed with `default-on-err` -> passes --strict.
    let handled_default = write_src(&dir, "r_default.@", "f x:t>n;default-on-err (num x) 0\n");
    let (ok_d, _, stderr_d) = run_ilo(&["check", "--strict", &handled_default]);
    assert!(ok_d, "default-on-err must pass --strict; stderr={stderr_d}");

    // Fixed with `!` propagation -> passes --strict.
    let handled_bang = write_src(&dir, "r_bang.@", "f x:t>R n t;v=num! x;~v\n");
    let (ok_b, _, stderr_b) = run_ilo(&["check", "--strict", &handled_bang]);
    assert!(
        ok_b,
        "propagated Result with ! must pass --strict; stderr={stderr_b}"
    );
}

// ── 4. Runtime capability enforcement (--sandbox / --allow-*) ────────────────

#[test]
fn sandbox_denies_rd_wr_env_or_and_allows_matching_flags() {
    let dir = TempDir::new().unwrap();
    let sample_file = dir.path().join("hello.txt");
    std::fs::write(&sample_file, "secret-payload").unwrap();
    let out_file = dir.path().join("written.txt");

    // 4a. `rd` blocked under `--sandbox`, allowed with `--sandbox --allow-fs=<dir>`.
    let rd_prog = write_src(
        &dir,
        "do_rd.@",
        &format!("main>R t t;rd \"{}\"\n", sample_file.display()),
    );
    let (ok_denied, stdout_d, stderr_d) = run_ilo(&["run", "--sandbox", &rd_prog]);
    assert!(
        !ok_denied,
        "rd must fail under --sandbox; stdout={stdout_d} stderr={stderr_d}"
    );
    assert!(
        stdout_d.contains("ILO-CAP-001") || stderr_d.contains("ILO-CAP-001"),
        "expected ILO-CAP-001; stdout={stdout_d} stderr={stderr_d}"
    );

    let allow_fs_dir = format!("--allow-fs={}", dir.path().display());
    let (ok_allowed, stdout_a, stderr_a) = run_ilo(&["run", "--sandbox", &allow_fs_dir, &rd_prog]);
    assert!(
        ok_allowed,
        "rd must succeed with --sandbox --allow-fs=<dir>; stdout={stdout_a} stderr={stderr_a}"
    );
    assert!(stdout_a.contains("secret-payload"), "stdout={stdout_a}");

    // 4b. `wr` blocked under `--sandbox` (file NOT created), allowed with `--allow-fs=<dir>`.
    let wr_prog = write_src(
        &dir,
        "do_wr.@",
        &format!("main>R t t;wr \"{}\" \"ok\"\n", out_file.display()),
    );
    let (ok_wr_denied, stdout_wd, stderr_wd) = run_ilo(&["run", "--sandbox", &wr_prog]);
    assert!(
        !ok_wr_denied,
        "wr must fail under --sandbox; stdout={stdout_wd} stderr={stderr_wd}"
    );
    assert!(!out_file.exists(), "denied wr must not create output file");

    let (ok_wr_allowed, _, stderr_wa) = run_ilo(&["run", "--sandbox", &allow_fs_dir, &wr_prog]);
    assert!(
        ok_wr_allowed,
        "wr must succeed with --allow-fs=<dir>; stderr={stderr_wa}"
    );
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "ok");

    // 4c. `env-or` blocked under `--sandbox`, allowed with `--allow-env=PATH`.
    let env_prog = write_src(&dir, "do_env_or.@", "main>t;env-or \"PATH\" \"fallback\"\n");
    let (ok_env_denied, stdout_ed, stderr_ed) = run_ilo(&["run", "--sandbox", &env_prog]);
    assert!(
        !ok_env_denied,
        "env-or must fail closed under --sandbox; stdout={stdout_ed} stderr={stderr_ed}"
    );
    assert!(
        stderr_ed.contains("ILO-CAP-001") || stderr_ed.contains("ILO-R019"),
        "expected cap error on env-or; stderr={stderr_ed}"
    );

    let (ok_env_allowed, stdout_ea, stderr_ea) =
        run_ilo(&["run", "--sandbox", "--allow-env=PATH", &env_prog]);
    assert!(
        ok_env_allowed,
        "env-or must succeed with --allow-env=PATH; stdout={stdout_ea} stderr={stderr_ea}"
    );
    assert!(!stdout_ea.trim().is_empty(), "expected PATH output");

    // 4d. Passing ANY `--allow-*` flag activates fail-closed mode:
    // `--allow-env=PATH` alone must still DENY `rd`!
    let (ok_cross_denied, stdout_cd, stderr_cd) = run_ilo(&["run", "--allow-env=PATH", &rd_prog]);
    assert!(
        !ok_cross_denied,
        "--allow-env=PATH alone must deny rd (fail-closed); stdout={stdout_cd} stderr={stderr_cd}"
    );
    assert!(
        stdout_cd.contains("ILO-CAP-001") || stderr_cd.contains("ILO-CAP-001"),
        "expected ILO-CAP-001; stdout={stdout_cd} stderr={stderr_cd}"
    );
}

// ── 5. Deterministic --max-steps budget enforcement ──────────────────────────

#[test]
fn max_steps_aborts_runaway_loop_and_allows_bounded_work() {
    let dir = TempDir::new().unwrap();
    let loop_prog = write_src(
        &dir,
        "spin.@",
        "main>n;total=0;@i 0..10000{total=+total i};total\n",
    );

    // Tight step budget aborts fail-closed with ILO-R018.
    let (ok_tight, _, stderr_tight) = run_ilo(&["run", "--max-steps", "50", &loop_prog]);
    assert!(!ok_tight, "tight --max-steps must abort runaway loop");
    assert!(
        stderr_tight.contains("ILO-R018"),
        "expected ILO-R018 in stderr; got: {stderr_tight}"
    );

    // Small bounded program finishes comfortably within step budget.
    let small_prog = write_src(
        &dir,
        "small.@",
        "main>n;total=0;@i 0..5{total=+total i};total\n",
    );
    let (ok_small, stdout_small, stderr_small) =
        run_ilo(&["run", "--max-steps", "5000", &small_prog]);
    assert!(
        ok_small,
        "bounded program should pass; stderr={stderr_small}"
    );
    assert_eq!(stdout_small.trim(), "10");
}

// ── 6. Diagnostic registry check for new codes ───────────────────────────────

#[test]
fn explain_documents_all_new_v26_9_diagnostic_codes() {
    for code in ["ILO-W051", "ILO-W060", "ILO-R018", "ILO-R019", "ILO-R703"] {
        let (ok, stdout, stderr) = run_ilo(&["explain", code]);
        assert!(ok, "ilo explain {code} failed; stderr={stderr}");
        assert!(
            stdout.contains(code),
            "ilo explain {code} missing code in output: {stdout}"
        );
    }
}

#[test]
fn check_json_max_steps_aborts_with_structured_ilo_r018_json() {
    let dir = TempDir::new().unwrap();
    let spin_test = write_src(
        &dir,
        "spin_test.@",
        "spin>n;total=0;@i 0..10000{total=+total i};total\ntest spin { ok spin 0 }\n",
    );
    let (ok, _, stderr) = run_ilo(&["check", "--json", "--max-steps", "40", &spin_test]);
    assert!(!ok, "runaway shadow test must abort on --max-steps");
    let line = stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .expect("expected JSON error line on stderr");
    let parsed: serde_json::Value =
        serde_json::from_str(line).expect("check --json --max-steps abort must emit valid JSON");
    assert_eq!(parsed["error"]["code"], "ILO-R018");
}
