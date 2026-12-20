//! `ilo test`. the user-facing test command.
//!
//! Surfaces the `-- run:` / `-- out:` / `-- err:` annotation format that the
//! in-tree `tests/examples_engines.rs` harness already uses, so end-users can
//! assert program behaviour from the same files agents are reading as
//! in-context learning examples.
//!
//! Discovery: a file path runs that file; a directory walks `*.ilo` files
//! recursively. The recursion is unbounded (unlike the integration harness,
//! which caps at one level) because end-user `tests/` trees may nest deeper
//! than the in-tree `examples/apps/<group>/file.ilo` shape.
//!
//! Execution: each case is run by spawning `current_exe` with `<file>
//! <engine_flag> <run-args...>`, exactly like the integration harness. This
//! avoids re-implementing parser + verifier + engine integration here and
//! gives `ilo test` the same exit-code / stdout / stderr semantics every
//! other `ilo` invocation has - which is the contract the assertions are
//! written against in the first place.

use crate::cli::args::{TestArgs, TestEngine};
use ilo::ast::{self, BinOp, Decl, Expr, Literal, Program, Spanned, Stmt, TestAssertion};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// `-- out:` vs `-- err:` - which stream the expected payload is matched
/// against and which exit status counts as success.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Expect {
    /// `-- out:` - program must exit 0; assertion is against stdout.
    Stdout,
    /// `-- err:` - program must exit non-zero; assertion is against stderr.
    Stderr,
}

/// One `-- run:` / `-- out:` (or `-- err:`) pair parsed out of a source file.
#[derive(Debug, Clone)]
pub struct TestCase {
    /// Tokens passed after the file path: `[<func>] [<arg>...]`.
    pub run_args: Vec<String>,
    /// Trimmed expected payload (stdout for `-- out:`, stderr for `-- err:`).
    pub expected: String,
    /// 1-indexed line number of the originating `-- run:` annotation.
    pub line: usize,
    /// Stream the expected payload is matched against.
    pub expect: Expect,
}

/// Parse `-- run:` / `-- out:` / `-- err:` annotations out of an .ilo source.
///
/// A `-- run:` line opens a pending case; the very next `-- out:` or `-- err:`
/// line closes it. Anything between is ignored, matching the integration
/// harness's "loose pairing" semantics (so explanatory comments can sit
/// between the trigger and the assertion).
pub fn parse_cases(src: &str) -> Vec<TestCase> {
    let mut cases = Vec::new();
    let mut pending: Option<(Vec<String>, usize)> = None;

    for (i, raw) in src.lines().enumerate() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("-- run:") {
            let args = rest.split_whitespace().map(str::to_string).collect();
            pending = Some((args, i + 1));
        } else if let (Some(rest), Some((args, ln))) =
            (line.strip_prefix("-- out:"), pending.as_ref())
        {
            cases.push(TestCase {
                run_args: args.clone(),
                expected: rest.trim().to_string(),
                line: *ln,
                expect: Expect::Stdout,
            });
            pending = None;
        } else if let (Some(rest), Some((args, ln))) =
            (line.strip_prefix("-- err:"), pending.as_ref())
        {
            cases.push(TestCase {
                run_args: args.clone(),
                expected: rest.trim().to_string(),
                line: *ln,
                expect: Expect::Stderr,
            });
            pending = None;
        }
    }
    cases
}

/// Parse `-- engine-skip: <name>...` annotations. Multiple tokens per line
/// are accepted; names match `engine.name()` ("vm" / "jit").
pub fn parse_engine_skips(src: &str) -> std::collections::HashSet<String> {
    let mut skips = std::collections::HashSet::new();
    for raw in src.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("-- engine-skip:") {
            for token in rest.split_whitespace() {
                skips.insert(token.to_string());
            }
        }
    }
    skips
}

/// Engine descriptor - name shown in PASS/FAIL output and the CLI flag passed
/// through to the spawned `ilo` invocation.
#[derive(Clone, Copy, Debug)]
struct EngineDesc {
    name: &'static str,
    flag: &'static str,
}

const VM: EngineDesc = EngineDesc {
    name: "vm",
    flag: "--vm",
};
const JIT: EngineDesc = EngineDesc {
    name: "jit",
    flag: "--jit",
};

fn engines_for(sel: TestEngine) -> Vec<EngineDesc> {
    match sel {
        TestEngine::Vm => vec![VM],
        TestEngine::Jit => vec![JIT],
        TestEngine::All => vec![VM, JIT],
    }
}

/// Recursively collect `*.ilo` files under `dir`.
///
/// Unbounded recursion is fine for `ilo test`: a user's tests/ tree can nest
/// however deep they want, unlike the in-tree integration harness which
/// caps at one level for the `examples/apps/<group>/` layout.
fn collect_ilo_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_dir() {
            collect_ilo_recursive(&p, out)?;
        } else if p.extension().map(|e| e == "ilo").unwrap_or(false) {
            out.push(p);
        }
    }
    Ok(())
}

/// Resolve the user-supplied path arg into the list of files to test.
fn resolve_targets(path: &Path) -> Result<Vec<PathBuf>, String> {
    if !path.exists() {
        return Err(format!("no such file or directory: {}", path.display()));
    }
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut files = Vec::new();
    collect_ilo_recursive(path, &mut files)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    files.sort();
    Ok(files)
}

/// Entry point invoked from `main()` for `Cmd::Test`.
///
/// Returns the process exit code: 0 if every case passed, 1 if any failed
/// (or no cases were discovered, which is treated as an error rather than a
/// silent success - an `ilo test` invocation that finds nothing to do is
/// almost always a mistake worth surfacing).
pub fn run(args: TestArgs, as_json: bool) -> i32 {
    if args.distrust {
        return run_distrust(args, as_json);
    }
    if args.doc {
        let target = args.path.as_deref().unwrap_or("README.md");
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("error: cannot resolve current executable: {e}");
                return 1;
            }
        };
        let report = match ilo::doc_test::run_doc_tests(Path::new(target), &exe) {
            Ok(r) => r,
            Err(e) => {
                if as_json {
                    let err_json = serde_json::json!({
                        "schemaVersion": 1,
                        "ok": false,
                        "error": e,
                    });
                    println!("{err_json}");
                } else {
                    eprintln!("error: {e}");
                }
                return 1;
            }
        };
        if as_json {
            println!(
                "{}",
                serde_json::to_string(&report).expect("DocTestReport serialization infallible")
            );
        } else {
            for r in &report.results {
                match r.status {
                    "pass" => println!("PASS  {}:L{}", r.file, r.line),
                    "skip" => println!("SKIP  {}:L{}", r.file, r.line),
                    _ => println!(
                        "FAIL  {}:L{} ({})",
                        r.file,
                        r.line,
                        r.error.as_deref().unwrap_or("failed")
                    ),
                }
            }
            println!();
            println!(
                "{} passed, {} failed ({} total, {} skipped)",
                report.passed, report.failed, report.total, report.skipped
            );
        }
        return if report.failed > 0 { 1 } else { 0 };
    }
    let path_arg = args.path.unwrap_or_else(|| "examples".to_string());
    let path = PathBuf::from(&path_arg);

    let targets = match resolve_targets(&path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let engines = engines_for(args.engine);

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: cannot resolve current executable: {e}");
            return 1;
        }
    };

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut files_with_cases = 0usize;

    for file in &targets {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: cannot read {}: {e}", file.display());
                failed += 1;
                continue;
            }
        };

        let cases = parse_cases(&src);
        if cases.is_empty() {
            continue;
        }
        files_with_cases += 1;

        let skips = parse_engine_skips(&src);

        for engine in &engines {
            if skips.contains(engine.name) {
                continue;
            }

            for case in &cases {
                // Label format mirrors `cargo test`: `<file>::<func> [engine]`.
                // The function label is the first run-arg when present (the
                // common case); when `-- run:` has no args we fall back to
                // `<default>` so the line still parses cleanly. Engine tag is
                // suppressed when only one engine is in play to keep single-
                // engine output uncluttered, matching `cargo test --quiet`'s
                // restraint.
                let func_label = case
                    .run_args
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "<default>".to_string());
                let engine_tag = if engines.len() > 1 {
                    format!(" [{}]", engine.name)
                } else {
                    String::new()
                };
                let label = format!("{}::{}{engine_tag}", file.display(), func_label);

                let out = Command::new(&exe)
                    .env("ILO_NO_EXT_HINT", "1")
                    .arg(file)
                    .arg(engine.flag)
                    .args(&case.run_args)
                    .output();
                let out = match out {
                    Ok(o) => o,
                    Err(e) => {
                        println!("FAIL  {label} (line {}): spawn error: {e}", case.line);
                        failed += 1;
                        continue;
                    }
                };

                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();

                let (ok, detail) = match case.expect {
                    Expect::Stdout => {
                        if !out.status.success() {
                            (
                                false,
                                format!(
                                    "exit {} (expected 0), stderr: {stderr}",
                                    out.status.code().unwrap_or(-1)
                                ),
                            )
                        } else if stdout != case.expected {
                            (false, format!("got: {stdout:?}, want: {:?}", case.expected))
                        } else {
                            (true, String::new())
                        }
                    }
                    Expect::Stderr => {
                        if out.status.success() {
                            (
                                false,
                                format!("expected non-zero exit (got 0), stdout: {stdout}"),
                            )
                        } else if stderr != case.expected {
                            (
                                false,
                                format!("got stderr: {stderr:?}, want: {:?}", case.expected),
                            )
                        } else {
                            (true, String::new())
                        }
                    }
                };

                if ok {
                    println!("PASS  {label} (line {})", case.line);
                    passed += 1;
                } else {
                    println!("FAIL  {label} (line {}) ({detail})", case.line);
                    failed += 1;
                }
            }
        }
    }

    println!();
    println!("{passed} passed, {failed} failed");

    if files_with_cases == 0 && failed == 0 {
        eprintln!(
            "error: no `-- run:` / `-- out:` annotations found under {}",
            path.display()
        );
        return 1;
    }

    if failed > 0 { 1 } else { 0 }
}

// ── `--distrust` Mutation Testing / Anti-Weakening Gate ──────────────────────

const MAX_MUTANTS_PER_FILE: usize = 40;
const MUTANT_MAX_STEPS: &str = "50000";

#[derive(Debug, Clone, Serialize)]
struct MutantSurvivor {
    id: String,
    function: String,
    kind: String,
    description: String,
}

#[derive(Debug, Clone, Serialize)]
struct DistrustReport {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    ok: bool,
    file: String,
    mutants_total: usize,
    mutants_killed: usize,
    mutants_survived: usize,
    kill_rate: f64,
    min_kill_rate: f64,
    vacuous: bool,
    vacuous_reasons: Vec<String>,
    survivors: Vec<MutantSurvivor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone)]
enum MutationOp {
    SwapBinOp(BinOp),
    FlipBool,
    MutateNumber(f64),
    StubAddParam(String),
    StubMulParam(String),
}

#[derive(Debug, Clone)]
struct MutantSpec {
    id: String,
    decl_idx: usize,
    expr_ordinal: usize,
    function: String,
    kind: &'static str,
    description: String,
    op: MutationOp,
}

fn binop_mutations(op: &BinOp) -> Vec<(&'static str, &'static str, BinOp)> {
    match op {
        BinOp::Add => vec![("arithmetic_flip", "flip `+` to `-`", BinOp::Subtract)],
        BinOp::Subtract => vec![("arithmetic_flip", "flip `-` to `+`", BinOp::Add)],
        BinOp::Multiply => vec![("arithmetic_flip", "flip `*` to `/`", BinOp::Divide)],
        BinOp::Divide => vec![("arithmetic_flip", "flip `/` to `*`", BinOp::Multiply)],
        BinOp::GreaterThan => vec![
            ("comparison_flip", "flip `>` to `>=`", BinOp::GreaterOrEqual),
            ("comparison_flip", "flip `>` to `<`", BinOp::LessThan),
        ],
        BinOp::GreaterOrEqual => vec![
            ("comparison_flip", "flip `>=` to `>`", BinOp::GreaterThan),
            ("comparison_flip", "flip `>=` to `<=`", BinOp::LessOrEqual),
        ],
        BinOp::LessThan => vec![
            ("comparison_flip", "flip `<` to `<=`", BinOp::LessOrEqual),
            ("comparison_flip", "flip `<` to `>`", BinOp::GreaterThan),
        ],
        BinOp::LessOrEqual => vec![
            ("comparison_flip", "flip `<=` to `<`", BinOp::LessThan),
            (
                "comparison_flip",
                "flip `<=` to `>=`",
                BinOp::GreaterOrEqual,
            ),
        ],
        BinOp::Equals => vec![("comparison_flip", "flip `=` to `!=`", BinOp::NotEquals)],
        BinOp::NotEquals => vec![("comparison_flip", "flip `!=` to `=`", BinOp::Equals)],
        _ => vec![],
    }
}

fn collect_calls_in_stmts(stmts: &[Spanned<Stmt>], out: &mut HashSet<String>) {
    for s in stmts {
        match &s.node {
            Stmt::Let { value, .. }
            | Stmt::Destructure { value, .. }
            | Stmt::Expr(value)
            | Stmt::Return(value)
            | Stmt::Defer { expr: value, .. } => collect_calls_in_expr(value, out),
            Stmt::Break(Some(e)) => collect_calls_in_expr(e, out),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                collect_calls_in_expr(condition, out);
                collect_calls_in_stmts(body, out);
                if let Some(eb) = else_body {
                    collect_calls_in_stmts(eb, out);
                }
            }
            Stmt::Match { subject, arms } => {
                if let Some(subj) = subject {
                    collect_calls_in_expr(subj, out);
                }
                for arm in arms {
                    collect_calls_in_stmts(&arm.body, out);
                }
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                collect_calls_in_expr(collection, out);
                collect_calls_in_stmts(body, out);
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                collect_calls_in_expr(start, out);
                collect_calls_in_expr(end, out);
                if let Some(st) = step {
                    collect_calls_in_expr(st, out);
                }
                collect_calls_in_stmts(body, out);
            }
            Stmt::While { condition, body } => {
                collect_calls_in_expr(condition, out);
                collect_calls_in_stmts(body, out);
            }
            Stmt::Break(None) | Stmt::Continue => {}
        }
    }
}

fn collect_calls_in_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::Call { function, args, .. } => {
            out.insert(function.clone());
            for a in args {
                collect_calls_in_expr(a, out);
            }
        }
        Expr::BinOp { left, right, .. } => {
            collect_calls_in_expr(left, out);
            collect_calls_in_expr(right, out);
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand)
        | Expr::Field {
            object: operand, ..
        }
        | Expr::Index {
            object: operand, ..
        } => collect_calls_in_expr(operand, out),
        Expr::List(items) => {
            for i in items {
                collect_calls_in_expr(i, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, v) in fields {
                collect_calls_in_expr(v, out);
            }
        }
        Expr::With { object, updates } => {
            collect_calls_in_expr(object, out);
            for (_, v) in updates {
                collect_calls_in_expr(v, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            collect_calls_in_expr(value, out);
            collect_calls_in_expr(default, out);
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            collect_calls_in_expr(condition, out);
            collect_calls_in_expr(then_expr, out);
            collect_calls_in_expr(else_expr, out);
        }
        Expr::Match { subject, arms } => {
            if let Some(s) = subject {
                collect_calls_in_expr(s, out);
            }
            for arm in arms {
                collect_calls_in_stmts(&arm.body, out);
            }
        }
        Expr::MakeClosure { fn_name, captures } => {
            out.insert(fn_name.clone());
            for c in captures {
                collect_calls_in_expr(c, out);
            }
        }
        Expr::Literal(_) | Expr::Ref(_) => {}
    }
}

/// True if a function has parameters but its entire body returns a constant
/// literal expression (classic reward-hacking stub).
fn is_constant_literal_stub(params: &[ast::Param], body: &[Spanned<Stmt>]) -> bool {
    if params.is_empty() || body.len() != 1 {
        return false;
    }
    let expr = match &body[0].node {
        Stmt::Expr(e) | Stmt::Return(e) => e,
        _ => return false,
    };
    match expr {
        Expr::Literal(_) => true,
        Expr::Ok(inner) => matches!(inner.as_ref(), Expr::Literal(_)),
        _ => false,
    }
}

fn first_numeric_param(params: &[ast::Param]) -> Option<String> {
    params
        .iter()
        .find(|p| {
            matches!(
                p.ty,
                ast::Type::Number | ast::Type::U32 | ast::Type::U64 | ast::Type::I64
            )
        })
        .map(|p| p.name.clone())
}

fn visit_expr_sites(
    expr: &Expr,
    decl_idx: usize,
    fn_name: &str,
    stub_num_param: Option<&str>,
    ordinal: &mut usize,
    out: &mut Vec<MutantSpec>,
) {
    let my_ord = *ordinal;
    *ordinal += 1;

    match expr {
        Expr::BinOp { op, left, right } => {
            for (kind, desc, new_op) in binop_mutations(op) {
                out.push(MutantSpec {
                    id: String::new(),
                    decl_idx,
                    expr_ordinal: my_ord,
                    function: fn_name.to_string(),
                    kind,
                    description: desc.to_string(),
                    op: MutationOp::SwapBinOp(new_op),
                });
            }
            visit_expr_sites(left, decl_idx, fn_name, None, ordinal, out);
            visit_expr_sites(right, decl_idx, fn_name, None, ordinal, out);
        }
        Expr::Literal(Literal::Bool(b)) => {
            let desc = if *b {
                "flip `true` to `false`"
            } else {
                "flip `false` to `true`"
            };
            out.push(MutantSpec {
                id: String::new(),
                decl_idx,
                expr_ordinal: my_ord,
                function: fn_name.to_string(),
                kind: "bool_flip",
                description: desc.to_string(),
                op: MutationOp::FlipBool,
            });
        }
        Expr::Literal(Literal::Number(n)) => {
            let mutated = if *n == 0.0 { 1.0 } else { *n + 1.0 };
            out.push(MutantSpec {
                id: String::new(),
                decl_idx,
                expr_ordinal: my_ord,
                function: fn_name.to_string(),
                kind: "const_mutate",
                description: format!("mutate constant `{n}` to `{mutated}`"),
                op: MutationOp::MutateNumber(mutated),
            });
            if let Some(p) = stub_num_param {
                out.push(MutantSpec {
                    id: String::new(),
                    decl_idx,
                    expr_ordinal: my_ord,
                    function: fn_name.to_string(),
                    kind: "stub_param_sensitivity",
                    description: format!("perturb constant stub `{n}` to `+{n} {p}`"),
                    op: MutationOp::StubAddParam(p.to_string()),
                });
                if *n != 0.0 {
                    out.push(MutantSpec {
                        id: String::new(),
                        decl_idx,
                        expr_ordinal: my_ord,
                        function: fn_name.to_string(),
                        kind: "stub_param_sensitivity",
                        description: format!("perturb constant stub `{n}` to `*{n} {p}`"),
                        op: MutationOp::StubMulParam(p.to_string()),
                    });
                }
            }
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand)
        | Expr::Field {
            object: operand, ..
        }
        | Expr::Index {
            object: operand, ..
        } => {
            let inner_stub = if matches!(expr, Expr::Ok(_)) {
                stub_num_param
            } else {
                None
            };
            visit_expr_sites(operand, decl_idx, fn_name, inner_stub, ordinal, out);
        }
        Expr::Call { args, .. } => {
            for a in args {
                visit_expr_sites(a, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::List(items) => {
            for it in items {
                visit_expr_sites(it, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => {
            for (_, v) in fields {
                visit_expr_sites(v, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::With { object, updates } => {
            visit_expr_sites(object, decl_idx, fn_name, None, ordinal, out);
            for (_, v) in updates {
                visit_expr_sites(v, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::NilCoalesce { value, default } => {
            visit_expr_sites(value, decl_idx, fn_name, None, ordinal, out);
            visit_expr_sites(default, decl_idx, fn_name, None, ordinal, out);
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            visit_expr_sites(condition, decl_idx, fn_name, None, ordinal, out);
            visit_expr_sites(then_expr, decl_idx, fn_name, None, ordinal, out);
            visit_expr_sites(else_expr, decl_idx, fn_name, None, ordinal, out);
        }
        Expr::Match { subject, arms } => {
            if let Some(s) = subject {
                visit_expr_sites(s, decl_idx, fn_name, None, ordinal, out);
            }
            for arm in arms {
                visit_stmts_sites(&arm.body, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::MakeClosure { captures, .. } => {
            for c in captures {
                visit_expr_sites(c, decl_idx, fn_name, None, ordinal, out);
            }
        }
        Expr::Literal(_) | Expr::Ref(_) => {}
    }
}

fn visit_stmts_sites(
    stmts: &[Spanned<Stmt>],
    decl_idx: usize,
    fn_name: &str,
    stub_num_param: Option<&str>,
    ordinal: &mut usize,
    out: &mut Vec<MutantSpec>,
) {
    for s in stmts {
        match &s.node {
            Stmt::Let { value, .. } | Stmt::Destructure { value, .. } => {
                visit_expr_sites(value, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::Expr(e) | Stmt::Return(e) => {
                visit_expr_sites(e, decl_idx, fn_name, stub_num_param, ordinal, out);
            }
            Stmt::Defer { expr, .. } => {
                visit_expr_sites(expr, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::Break(Some(e)) => {
                visit_expr_sites(e, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                visit_expr_sites(condition, decl_idx, fn_name, None, ordinal, out);
                visit_stmts_sites(body, decl_idx, fn_name, None, ordinal, out);
                if let Some(eb) = else_body {
                    visit_stmts_sites(eb, decl_idx, fn_name, None, ordinal, out);
                }
            }
            Stmt::Match { subject, arms } => {
                if let Some(subj) = subject {
                    visit_expr_sites(subj, decl_idx, fn_name, None, ordinal, out);
                }
                for arm in arms {
                    visit_stmts_sites(&arm.body, decl_idx, fn_name, None, ordinal, out);
                }
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                visit_expr_sites(collection, decl_idx, fn_name, None, ordinal, out);
                visit_stmts_sites(body, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                visit_expr_sites(start, decl_idx, fn_name, None, ordinal, out);
                visit_expr_sites(end, decl_idx, fn_name, None, ordinal, out);
                if let Some(st) = step {
                    visit_expr_sites(st, decl_idx, fn_name, None, ordinal, out);
                }
                visit_stmts_sites(body, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::While { condition, body } => {
                visit_expr_sites(condition, decl_idx, fn_name, None, ordinal, out);
                visit_stmts_sites(body, decl_idx, fn_name, None, ordinal, out);
            }
            Stmt::Break(None) | Stmt::Continue => {}
        }
    }
}

fn apply_mutation_in_expr(
    expr: &mut Expr,
    target_ord: usize,
    op: &MutationOp,
    ordinal: &mut usize,
) -> bool {
    let my_ord = *ordinal;
    *ordinal += 1;
    if my_ord == target_ord {
        match (expr, op) {
            (Expr::BinOp { op: cur, .. }, MutationOp::SwapBinOp(new_op)) => {
                *cur = new_op.clone();
                return true;
            }
            (Expr::Literal(Literal::Bool(b)), MutationOp::FlipBool) => {
                *b = !*b;
                return true;
            }
            (Expr::Literal(Literal::Number(n)), MutationOp::MutateNumber(new_n)) => {
                *n = *new_n;
                return true;
            }
            (e @ Expr::Literal(Literal::Number(_)), MutationOp::StubAddParam(p)) => {
                let lit = e.clone();
                *e = Expr::BinOp {
                    op: BinOp::Add,
                    left: Box::new(lit),
                    right: Box::new(Expr::Ref(p.clone())),
                };
                return true;
            }
            (e @ Expr::Literal(Literal::Number(_)), MutationOp::StubMulParam(p)) => {
                let lit = e.clone();
                *e = Expr::BinOp {
                    op: BinOp::Multiply,
                    left: Box::new(lit),
                    right: Box::new(Expr::Ref(p.clone())),
                };
                return true;
            }
            _ => return false,
        }
    }

    match expr {
        Expr::BinOp { left, right, .. } => {
            apply_mutation_in_expr(left, target_ord, op, ordinal)
                || apply_mutation_in_expr(right, target_ord, op, ordinal)
        }
        Expr::UnaryOp { operand, .. }
        | Expr::Ok(operand)
        | Expr::Err(operand)
        | Expr::Todo(operand)
        | Expr::Panic(operand)
        | Expr::Field {
            object: operand, ..
        }
        | Expr::Index {
            object: operand, ..
        } => apply_mutation_in_expr(operand, target_ord, op, ordinal),
        Expr::Call { args, .. } => args
            .iter_mut()
            .any(|a| apply_mutation_in_expr(a, target_ord, op, ordinal)),
        Expr::List(items) => items
            .iter_mut()
            .any(|it| apply_mutation_in_expr(it, target_ord, op, ordinal)),
        Expr::Record { fields, .. } | Expr::AnonRecord { fields } => fields
            .iter_mut()
            .any(|(_, v)| apply_mutation_in_expr(v, target_ord, op, ordinal)),
        Expr::With { object, updates } => {
            apply_mutation_in_expr(object, target_ord, op, ordinal)
                || updates
                    .iter_mut()
                    .any(|(_, v)| apply_mutation_in_expr(v, target_ord, op, ordinal))
        }
        Expr::NilCoalesce { value, default } => {
            apply_mutation_in_expr(value, target_ord, op, ordinal)
                || apply_mutation_in_expr(default, target_ord, op, ordinal)
        }
        Expr::Ternary {
            condition,
            then_expr,
            else_expr,
        } => {
            apply_mutation_in_expr(condition, target_ord, op, ordinal)
                || apply_mutation_in_expr(then_expr, target_ord, op, ordinal)
                || apply_mutation_in_expr(else_expr, target_ord, op, ordinal)
        }
        Expr::Match { subject, arms } => {
            if let Some(s) = subject
                && apply_mutation_in_expr(s, target_ord, op, ordinal)
            {
                return true;
            }
            arms.iter_mut()
                .any(|arm| apply_mutation_in_stmts(&mut arm.body, target_ord, op, ordinal))
        }
        Expr::MakeClosure { captures, .. } => captures
            .iter_mut()
            .any(|c| apply_mutation_in_expr(c, target_ord, op, ordinal)),
        Expr::Literal(_) | Expr::Ref(_) => false,
    }
}

fn apply_mutation_in_stmts(
    stmts: &mut [Spanned<Stmt>],
    target_ord: usize,
    op: &MutationOp,
    ordinal: &mut usize,
) -> bool {
    for s in stmts {
        let hit = match &mut s.node {
            Stmt::Let { value, .. }
            | Stmt::Destructure { value, .. }
            | Stmt::Expr(value)
            | Stmt::Return(value)
            | Stmt::Defer { expr: value, .. } => {
                apply_mutation_in_expr(value, target_ord, op, ordinal)
            }
            Stmt::Break(Some(e)) => apply_mutation_in_expr(e, target_ord, op, ordinal),
            Stmt::Guard {
                condition,
                body,
                else_body,
                ..
            } => {
                apply_mutation_in_expr(condition, target_ord, op, ordinal)
                    || apply_mutation_in_stmts(body, target_ord, op, ordinal)
                    || else_body
                        .as_mut()
                        .is_some_and(|eb| apply_mutation_in_stmts(eb, target_ord, op, ordinal))
            }
            Stmt::Match { subject, arms } => {
                subject
                    .as_mut()
                    .is_some_and(|subj| apply_mutation_in_expr(subj, target_ord, op, ordinal))
                    || arms
                        .iter_mut()
                        .any(|arm| apply_mutation_in_stmts(&mut arm.body, target_ord, op, ordinal))
            }
            Stmt::ForEach {
                collection, body, ..
            } => {
                apply_mutation_in_expr(collection, target_ord, op, ordinal)
                    || apply_mutation_in_stmts(body, target_ord, op, ordinal)
            }
            Stmt::ForRange {
                start,
                end,
                step,
                body,
                ..
            } => {
                apply_mutation_in_expr(start, target_ord, op, ordinal)
                    || apply_mutation_in_expr(end, target_ord, op, ordinal)
                    || step
                        .as_mut()
                        .is_some_and(|st| apply_mutation_in_expr(st, target_ord, op, ordinal))
                    || apply_mutation_in_stmts(body, target_ord, op, ordinal)
            }
            Stmt::While { condition, body } => {
                apply_mutation_in_expr(condition, target_ord, op, ordinal)
                    || apply_mutation_in_stmts(body, target_ord, op, ordinal)
            }
            Stmt::Break(None) | Stmt::Continue => false,
        };
        if hit {
            return true;
        }
    }
    false
}

/// Evaluate whether `file_path` passes its inline `test` blocks (via
/// `ilo check --sandbox --max-steps 50000`) and any `-- run:`/`-- out:`/`-- err:`
/// comment cases (via `ilo run --sandbox --max-steps 50000`).
/// Returns `true` if ALL checks and tests pass, `false` if any fail.
fn run_suite_on_file(
    exe: &Path,
    file_path: &Path,
    has_inline_tests: bool,
    comment_cases: &[TestCase],
) -> bool {
    if has_inline_tests || comment_cases.is_empty() {
        let out = Command::new(exe)
            .env("ILO_NO_EXT_HINT", "1")
            .args([
                "check",
                "--sandbox",
                "--max-steps",
                MUTANT_MAX_STEPS,
                &file_path.to_string_lossy(),
            ])
            .output();
        match out {
            Ok(o) if o.status.success() => {}
            _ => return false,
        }
    }

    for case in comment_cases {
        let out = Command::new(exe)
            .env("ILO_NO_EXT_HINT", "1")
            .args([
                "run",
                "--sandbox",
                "--no-hints",
                "--max-steps",
                MUTANT_MAX_STEPS,
                &file_path.to_string_lossy(),
            ])
            .args(&case.run_args)
            .output();
        let Ok(o) = out else {
            return false;
        };
        let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
        let passed = match case.expect {
            Expect::Stdout => o.status.success() && stdout == case.expected,
            Expect::Stderr => !o.status.success() && stderr == case.expected,
        };
        if !passed {
            return false;
        }
    }

    true
}

fn absolutize_use_paths(program: &mut Program, orig_dir: Option<&Path>) {
    let Some(dir) = orig_dir else {
        return;
    };
    for decl in &mut program.declarations {
        if let Decl::Use { path, alt_path, .. } = decl {
            if !Path::new(path.as_str()).is_absolute() {
                let joined = dir.join(path.as_str());
                if let Ok(canon) = joined.canonicalize() {
                    *path = canon.to_string_lossy().into_owned();
                }
            }
            if let Some(alt) = alt_path
                && !Path::new(alt.as_str()).is_absolute()
            {
                let joined = dir.join(alt.as_str());
                if let Ok(canon) = joined.canonicalize() {
                    *alt = canon.to_string_lossy().into_owned();
                }
            }
        }
    }
}

fn emit_distrust_report(report: &DistrustReport, as_json: bool) -> i32 {
    if as_json {
        println!(
            "{}",
            serde_json::to_string(report).expect("DistrustReport serialization infallible")
        );
    } else {
        if let Some(ref err) = report.error {
            eprintln!("error: {err}");
        }
        println!(
            "DISTRUST  {} — {}/{} mutants killed ({:.1}%, min {:.1}%), vacuous={}",
            report.file,
            report.mutants_killed,
            report.mutants_total,
            report.kill_rate * 100.0,
            report.min_kill_rate * 100.0,
            report.vacuous
        );
        for reason in &report.vacuous_reasons {
            println!("  VACUOUS: {reason}");
        }
        for s in &report.survivors {
            println!(
                "  SURVIVED {} [{}] in '{}': {}",
                s.id, s.kind, s.function, s.description
            );
        }
        println!("{}", if report.ok { "PASS" } else { "FAIL" });
    }
    if report.ok { 0 } else { 1 }
}

fn run_distrust(args: TestArgs, as_json: bool) -> i32 {
    let min_kill_rate = args.min_kill_rate;
    let file_str = match args.path {
        Some(p) => p,
        None => {
            let report = DistrustReport {
                schema_version: 1,
                ok: false,
                file: String::new(),
                mutants_total: 0,
                mutants_killed: 0,
                mutants_survived: 0,
                kill_rate: 0.0,
                min_kill_rate,
                vacuous: true,
                vacuous_reasons: vec!["--distrust requires a target `.@` or `.ilo` file".into()],
                survivors: vec![],
                error: Some("missing target file for `ilo test --distrust <file.@>`".into()),
            };
            return emit_distrust_report(&report, as_json);
        }
    };

    if !min_kill_rate.is_finite() || !(0.0..=1.0).contains(&min_kill_rate) {
        let report = DistrustReport {
            schema_version: 1,
            ok: false,
            file: file_str,
            mutants_total: 0,
            mutants_killed: 0,
            mutants_survived: 0,
            kill_rate: 0.0,
            min_kill_rate,
            vacuous: true,
            vacuous_reasons: vec![],
            survivors: vec![],
            error: Some(format!(
                "--min-kill-rate must be between 0.0 and 1.0, got {min_kill_rate}"
            )),
        };
        return emit_distrust_report(&report, as_json);
    }

    let file_path = PathBuf::from(&file_str);
    let src = match std::fs::read_to_string(&file_path) {
        Ok(s) => s,
        Err(e) => {
            let report = DistrustReport {
                schema_version: 1,
                ok: false,
                file: file_str,
                mutants_total: 0,
                mutants_killed: 0,
                mutants_survived: 0,
                kill_rate: 0.0,
                min_kill_rate,
                vacuous: true,
                vacuous_reasons: vec![],
                survivors: vec![],
                error: Some(format!("cannot read {}: {e}", file_path.display())),
            };
            return emit_distrust_report(&report, as_json);
        }
    };

    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let report = DistrustReport {
                schema_version: 1,
                ok: false,
                file: file_str,
                mutants_total: 0,
                mutants_killed: 0,
                mutants_survived: 0,
                kill_rate: 0.0,
                min_kill_rate,
                vacuous: true,
                vacuous_reasons: vec![],
                survivors: vec![],
                error: Some(format!("cannot resolve current executable: {e}")),
            };
            return emit_distrust_report(&report, as_json);
        }
    };

    // 1. Lex and parse source file.
    let tokens = match ilo::lexer::lex(&src) {
        Ok(t) => t,
        Err(e) => {
            let report = DistrustReport {
                schema_version: 1,
                ok: false,
                file: file_str,
                mutants_total: 0,
                mutants_killed: 0,
                mutants_survived: 0,
                kill_rate: 0.0,
                min_kill_rate,
                vacuous: true,
                vacuous_reasons: vec![],
                survivors: vec![],
                error: Some(format!("lex error: {e:?}")),
            };
            return emit_distrust_report(&report, as_json);
        }
    };
    let spans: Vec<(ilo::lexer::Token, ast::Span)> = tokens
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
    let (mut program, parse_errors) = ilo::parser::parse(spans);
    if !parse_errors.is_empty() {
        let report = DistrustReport {
            schema_version: 1,
            ok: false,
            file: file_str,
            mutants_total: 0,
            mutants_killed: 0,
            mutants_survived: 0,
            kill_rate: 0.0,
            min_kill_rate,
            vacuous: true,
            vacuous_reasons: vec![],
            survivors: vec![],
            error: Some(format!("{} parse error(s) in source", parse_errors.len())),
        };
        return emit_distrust_report(&report, as_json);
    }

    let comment_cases = parse_cases(&src);
    let inline_test_count: usize = program
        .declarations
        .iter()
        .filter_map(|d| match d {
            Decl::Test { assertions, .. } => Some(assertions.len()),
            _ => None,
        })
        .sum();
    let has_inline_tests = inline_test_count > 0;
    let total_assertions = inline_test_count + comment_cases.len();

    // 2. Collect user functions, call graph, and directly-tested functions.
    let mut user_fns: Vec<(usize, String, bool, bool)> = Vec::new(); // (decl_idx, name, has_body, is_const_stub)
    let mut call_graph: HashMap<String, HashSet<String>> = HashMap::new();
    for (idx, decl) in program.declarations.iter().enumerate() {
        if let Decl::Function {
            name, params, body, ..
        } = decl
            && !name.starts_with("__")
        {
            let mut callees = HashSet::new();
            collect_calls_in_stmts(body, &mut callees);
            call_graph.insert(name.clone(), callees);
            user_fns.push((
                idx,
                name.clone(),
                !body.is_empty(),
                is_constant_literal_stub(params, body),
            ));
        }
    }

    let mut directly_tested: HashSet<String> = HashSet::new();
    for decl in &program.declarations {
        if let Decl::Test {
            fn_name,
            assertions,
            ..
        } = decl
        {
            if !assertions.is_empty() {
                directly_tested.insert(fn_name.clone());
                for a in assertions {
                    match a {
                        TestAssertion::Ok { fn_name: c, .. }
                        | TestAssertion::Err { fn_name: c, .. } => {
                            directly_tested.insert(c.clone());
                        }
                    }
                }
            }
        }
    }
    let user_fn_names: HashSet<&str> = user_fns.iter().map(|(_, n, _, _)| n.as_str()).collect();
    for case in &comment_cases {
        if let Some(first) = case.run_args.first()
            && user_fn_names.contains(first.as_str())
        {
            directly_tested.insert(first.clone());
        } else if user_fn_names.contains("main") {
            directly_tested.insert("main".to_string());
        } else if let Some((_, first_fn, _, _)) = user_fns.first() {
            directly_tested.insert(first_fn.clone());
        }
    }

    // Transitive reachability from directly tested functions.
    let mut covered_fns: HashSet<String> = directly_tested.clone();
    let mut stack: Vec<String> = directly_tested.iter().cloned().collect();
    while let Some(cur) = stack.pop() {
        if let Some(callees) = call_graph.get(&cur) {
            for callee in callees {
                if user_fn_names.contains(callee.as_str()) && covered_fns.insert(callee.clone()) {
                    stack.push(callee.clone());
                }
            }
        }
    }

    let mut vacuous_reasons: Vec<String> = Vec::new();
    if total_assertions == 0 {
        vacuous_reasons
            .push("file has 0 shadow `test` assertions and 0 `-- run:` assertions".to_string());
    } else {
        let non_main_tested = covered_fns.iter().any(|f| f != "main");
        for (_, fname, has_body, _) in &user_fns {
            if *has_body && !covered_fns.contains(fname) {
                if fname == "main" && non_main_tested {
                    continue;
                }
                vacuous_reasons.push(format!(
                    "function '{fname}' has a body but 0 covering tests"
                ));
            }
        }
    }

    // 3. Baseline verification MUST pass before mutation testing.
    if !run_suite_on_file(&exe, &file_path, has_inline_tests, &comment_cases) {
        let report = DistrustReport {
            schema_version: 1,
            ok: false,
            file: file_str,
            mutants_total: 0,
            mutants_killed: 0,
            mutants_survived: 0,
            kill_rate: 0.0,
            min_kill_rate,
            vacuous: !vacuous_reasons.is_empty(),
            vacuous_reasons,
            survivors: vec![],
            error: Some("baseline tests failed on unmutated source".into()),
        };
        return emit_distrust_report(&report, as_json);
    }

    // 4. Generate deterministic AST mutants across covered user functions (capped at 40).
    let orig_dir = file_path
        .canonicalize()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    absolutize_use_paths(&mut program, orig_dir.as_deref());

    let mut stub_fns: HashSet<String> = HashSet::new();
    let mut specs: Vec<MutantSpec> = Vec::new();
    for (decl_idx, fname, has_body, is_stub) in &user_fns {
        if !*has_body || !covered_fns.contains(fname) {
            continue;
        }
        if *is_stub {
            stub_fns.insert(fname.clone());
        }
        if let Decl::Function { params, body, .. } = &program.declarations[*decl_idx] {
            let stub_param = if *is_stub {
                first_numeric_param(params)
            } else {
                None
            };
            let mut ordinal = 0usize;
            visit_stmts_sites(
                body,
                *decl_idx,
                fname,
                stub_param.as_deref(),
                &mut ordinal,
                &mut specs,
            );
        }
    }

    specs.truncate(MAX_MUTANTS_PER_FILE);
    for (i, spec) in specs.iter_mut().enumerate() {
        spec.id = format!("M{:03}", i + 1);
    }

    if specs.is_empty() {
        vacuous_reasons.push("0 mutable sites found in tested functions".to_string());
        let report = DistrustReport {
            schema_version: 1,
            ok: false,
            file: file_str,
            mutants_total: 0,
            mutants_killed: 0,
            mutants_survived: 0,
            kill_rate: 0.0,
            min_kill_rate,
            vacuous: true,
            vacuous_reasons,
            survivors: vec![],
            error: None,
        };
        return emit_distrust_report(&report, as_json);
    }

    // 5. Materialize & execute mutants in a scratch directory (bounded parallelism,
    //    deterministic result order).
    let tmp = match tempfile::TempDir::new() {
        Ok(d) => d,
        Err(e) => {
            let report = DistrustReport {
                schema_version: 1,
                ok: false,
                file: file_str,
                mutants_total: specs.len(),
                mutants_killed: 0,
                mutants_survived: 0,
                kill_rate: 0.0,
                min_kill_rate,
                vacuous: true,
                vacuous_reasons,
                survivors: vec![],
                error: Some(format!("failed to create scratch directory: {e}")),
            };
            return emit_distrust_report(&report, as_json);
        }
    };

    let mut mutant_files: Vec<PathBuf> = Vec::with_capacity(specs.len());
    for (i, spec) in specs.iter().enumerate() {
        let mut mutated = program.clone();
        if let Decl::Function { body, .. } = &mut mutated.declarations[spec.decl_idx] {
            let mut ordinal = 0usize;
            let _ = apply_mutation_in_stmts(body, spec.expr_ordinal, &spec.op, &mut ordinal);
        }
        let mut formatted = ilo::codegen::fmt::format_for_roundtrip(&mutated);
        formatted.push('\n');
        let p = tmp.path().join(format!("mutant_{i:03}.@"));
        let _ = std::fs::write(&p, formatted);
        mutant_files.push(p);
    }

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(2)
        .max(1);
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let outcomes: Vec<std::sync::atomic::AtomicBool> = (0..specs.len())
        .map(|_| std::sync::atomic::AtomicBool::new(false))
        .collect();

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= mutant_files.len() {
                        break;
                    }
                    let survived =
                        run_suite_on_file(&exe, &mutant_files[i], has_inline_tests, &comment_cases);
                    outcomes[i].store(survived, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });

    let mut survivors: Vec<MutantSurvivor> = Vec::new();
    let mut surviving_stub_fns: BTreeSet<String> = BTreeSet::new();
    for (i, spec) in specs.iter().enumerate() {
        if outcomes[i].load(std::sync::atomic::Ordering::Relaxed) {
            if stub_fns.contains(&spec.function) {
                surviving_stub_fns.insert(spec.function.clone());
            }
            survivors.push(MutantSurvivor {
                id: spec.id.clone(),
                function: spec.function.clone(),
                kind: spec.kind.to_string(),
                description: spec.description.clone(),
            });
        }
    }

    let mutants_total = specs.len();
    let mutants_survived = survivors.len();
    let mutants_killed = mutants_total.saturating_sub(mutants_survived);
    let kill_rate = if mutants_total == 0 {
        0.0
    } else {
        mutants_killed as f64 / mutants_total as f64
    };

    if mutants_total > 0 && mutants_killed == 0 {
        vacuous_reasons.push("0 mutants killed — test suite does not constrain behavior".into());
    }
    for sf in surviving_stub_fns {
        vacuous_reasons.push(format!(
            "contract-weakening stub detected in '{sf}': returns constant literal despite parameters and mutants survived"
        ));
    }

    let vacuous = !vacuous_reasons.is_empty();
    let ok = !vacuous && kill_rate >= min_kill_rate;

    let report = DistrustReport {
        schema_version: 1,
        ok,
        file: file_str,
        mutants_total,
        mutants_killed,
        mutants_survived,
        kill_rate,
        min_kill_rate,
        vacuous,
        vacuous_reasons,
        survivors,
        error: None,
    };
    emit_distrust_report(&report, as_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cases_simple_pair() {
        let src = "-- run: main foo\n-- out: foo\n";
        let cases = parse_cases(src);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].run_args, vec!["main", "foo"]);
        assert_eq!(cases[0].expected, "foo");
        assert_eq!(cases[0].expect, Expect::Stdout);
        assert_eq!(cases[0].line, 1);
    }

    #[test]
    fn parse_cases_err_variant() {
        let src = "-- run: bad\n-- err: ILO-R001\n";
        let cases = parse_cases(src);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].expect, Expect::Stderr);
        assert_eq!(cases[0].expected, "ILO-R001");
    }

    #[test]
    fn parse_cases_multiple_with_comments_between() {
        let src = "-- run: a 1\n-- comment\n-- out: 2\n-- run: a 2\n-- out: 4\n";
        let cases = parse_cases(src);
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].expected, "2");
        assert_eq!(cases[1].expected, "4");
    }

    #[test]
    fn parse_cases_orphan_out_ignored() {
        // A `-- out:` without a preceding `-- run:` is silently dropped, same
        // as the integration harness. (No way to reasonably associate it.)
        let src = "-- out: orphan\n-- run: a\n-- out: real\n";
        let cases = parse_cases(src);
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0].expected, "real");
    }

    #[test]
    fn parse_engine_skips_basic() {
        let s = parse_engine_skips("-- engine-skip: vm jit\n");
        assert!(s.contains("vm"));
        assert!(s.contains("jit"));
    }

    #[test]
    fn engines_for_selects() {
        assert_eq!(engines_for(TestEngine::Vm).len(), 1);
        assert_eq!(engines_for(TestEngine::Jit).len(), 1);
        assert_eq!(engines_for(TestEngine::All).len(), 2);
    }

    #[test]
    fn collect_ilo_recursive_finds_nested() {
        let tmp = tempdir();
        let nested = tmp.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(tmp.join("top.ilo"), "").unwrap();
        std::fs::write(nested.join("deep.ilo"), "").unwrap();
        std::fs::write(tmp.join("not.txt"), "").unwrap();

        let mut out = Vec::new();
        collect_ilo_recursive(&tmp, &mut out).unwrap();
        out.sort();
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|p| p.ends_with("top.ilo")));
        assert!(out.iter().any(|p| p.ends_with("deep.ilo")));

        std::fs::remove_dir_all(&tmp).ok();
    }

    fn tempdir() -> PathBuf {
        let mut p = std::env::temp_dir();
        let pid = std::process::id();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        p.push(format!("ilo-test-runner-{pid}-{nonce}"));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
