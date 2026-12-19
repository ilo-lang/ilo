//! Milestone 3 (ilo v26.9) — CLI-visible `#observe` structured records and
//! CI-executed Markdown doc tests (`ilo test --doc <file.md>`).

use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn ilo_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ilo"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

// ── 1. #observe in `ilo run --json` ──────────────────────────────────────────

#[test]
fn observe_emits_structured_records_in_run_json_and_passes_value_through() {
    let dir = TempDir::new().unwrap();
    let src_path = dir.path().join("obs_run.@");
    let src = "\
calc x:n>n
  doubled=#observe \"doubled\" *x 2
  #observe doubled
  +doubled 1
";
    std::fs::write(&src_path, src).unwrap();

    // Must pass `--strict` too (pure observation does not require /io).
    let (ok_check, _, stderr_c) = run_ilo(&["check", "--strict", src_path.to_str().unwrap()]);
    assert!(
        ok_check,
        "check --strict with #observe must pass; stderr={stderr_c}"
    );

    let (ok, stdout, stderr) =
        run_ilo(&["run", "--json", src_path.to_str().unwrap(), "calc", "10"]);
    assert!(
        ok,
        "ilo run --json must pass; stdout={stdout} stderr={stderr}"
    );

    let parsed: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout must be valid JSON");
    assert_eq!(parsed["ok"], 21);

    let obs = parsed["observations"]
        .as_array()
        .expect("observations array must be present");
    assert_eq!(obs.len(), 2, "expected 2 observation records: {obs:?}");

    assert_eq!(obs[0]["kind"], "observe");
    assert_eq!(obs[0]["label"], "doubled");
    assert_eq!(obs[0]["value"], 20);
    assert_eq!(obs[0]["line"], 2);

    assert_eq!(obs[1]["kind"], "observe");
    assert_eq!(obs[1]["label"], "doubled");
    assert_eq!(obs[1]["value"], 20);
    assert_eq!(obs[1]["line"], 3);
}

// ── 2. #observe during `ilo check --json` shadow tests ───────────────────────

#[test]
fn observe_emits_structured_records_during_check_json_shadow_tests() {
    let dir = TempDir::new().unwrap();
    let src_path = dir.path().join("obs_check.@");
    let src = "\
triple x:n>n
  res=#observe \"tripled\" *x 3
  res
test triple { ok triple 4 12 }
";
    std::fs::write(&src_path, src).unwrap();

    let (ok, stdout, stderr) = run_ilo(&["check", "--json", src_path.to_str().unwrap()]);
    assert!(
        ok,
        "ilo check --json must pass; stdout={stdout} stderr={stderr}"
    );

    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("each observe line must be valid JSON"))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "expected 1 shadow-test observe event; got {lines:?}"
    );
    assert_eq!(lines[0]["kind"], "observe");
    assert_eq!(lines[0]["label"], "tripled");
    assert_eq!(lines[0]["value"], 12);
    assert_eq!(lines[0]["line"], 2);
}

// ── 3. Bare `#` remains a lex error (no syntax regression) ───────────────────

#[test]
fn bare_hash_still_fails_lexing() {
    let dir = TempDir::new().unwrap();
    let src_path = dir.path().join("bad_hash.@");
    std::fs::write(&src_path, "# python comment\nf>n;1\n").unwrap();
    let (ok, _, _) = run_ilo(&["check", src_path.to_str().unwrap()]);
    assert!(!ok, "bare `#` comment must still fail lexing");
}

// ── 4. `ilo test --doc`: pass, ignore, compile_fail, and intentional failure ─

#[test]
fn doc_test_passes_valid_markdown_with_ignore_and_compile_fail() {
    let dir = TempDir::new().unwrap();
    let md_path = dir.path().join("good.md");
    let md = "\
# Good Docs

```ilo
add a:n b:n>n;+a b
test add { ok add 2 3 5 }
```

```@
prnt +10 20
```

```ilo ignore
this is not valid ilo code at all $$$
```

```ilo compile_fail
bad>n;\"not-a-number\"
```

```bash
echo skipped non-ilo fence
```
";
    std::fs::write(&md_path, md).unwrap();

    let (ok, stdout, stderr) = run_ilo(&["test", "--doc", md_path.to_str().unwrap(), "--json"]);
    assert!(
        ok,
        "valid doc-test must exit 0; stdout={stdout} stderr={stderr}"
    );
    let report: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("doc test --json must output valid JSON");
    assert_eq!(report["total"], 3);
    assert_eq!(report["passed"], 3);
    assert_eq!(report["failed"], 0);
    assert_eq!(report["skipped"], 1);
}

#[test]
fn doc_test_fails_closed_on_broken_snippet_with_line_number() {
    let dir = TempDir::new().unwrap();
    let md_path = dir.path().join("broken.md");
    let md = "\
# Broken Docs

```ilo
okfn x:n>n;+x 1
```

```ilo
broken>n;\"wrong-return-type\"
```
";
    std::fs::write(&md_path, md).unwrap();

    let (ok, stdout, stderr) = run_ilo(&["test", "--doc", md_path.to_str().unwrap(), "--json"]);
    assert!(
        !ok,
        "broken doc snippet must exit non-zero; stdout={stdout} stderr={stderr}"
    );

    let report: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("broken doc test --json must output valid JSON");
    assert_eq!(report["total"], 2);
    assert_eq!(report["passed"], 1);
    assert_eq!(report["failed"], 1);

    let results = report["results"].as_array().unwrap();
    assert_eq!(results[1]["status"], "fail");
    assert_eq!(results[1]["line"], 8);
    assert!(results[1]["error"].as_str().unwrap().contains("ILO-T008"));
}

// ── 5. Real repository docs pass `ilo test --doc` ────────────────────────────

#[test]
fn doc_test_passes_on_compact_spec_and_skill_md() {
    let compact = repo_root().join("compact-spec.md");
    let (ok_c, stdout_c, stderr_c) =
        run_ilo(&["test", "--doc", compact.to_str().unwrap(), "--json"]);
    assert!(
        ok_c,
        "compact-spec.md doc tests must pass; stdout={stdout_c} stderr={stderr_c}"
    );
    let rep_c: serde_json::Value = serde_json::from_str(stdout_c.trim()).unwrap();
    assert!(rep_c["total"].as_u64().unwrap() >= 5, "rep_c={rep_c}");
    assert_eq!(rep_c["failed"], 0, "rep_c={rep_c}");

    let skill = repo_root().join("skills/ilo/SKILL.md");
    let (ok_s, stdout_s, stderr_s) = run_ilo(&["test", "--doc", skill.to_str().unwrap(), "--json"]);
    assert!(
        ok_s,
        "skills/ilo/SKILL.md doc tests must pass; stdout={stdout_s} stderr={stderr_s}"
    );
    let rep_s: serde_json::Value = serde_json::from_str(stdout_s.trim()).unwrap();
    assert!(rep_s["total"].as_u64().unwrap() >= 2, "rep_s={rep_s}");
    assert_eq!(rep_s["failed"], 0, "rep_s={rep_s}");
}
