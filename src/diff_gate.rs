//! Built-in `ilo diff --base <rev>` structural policy & base-commit invariant gate.
//!
//! Promotes `.github/reviewer/mapper.py`'s trusted-base invariant enforcement into
//! native Rust and extends it with structural AST diff checks on `.@`/`.ilo` and
//! source files:
//!
//! 1. **Trusted-base invariant gate:** reads `engineering/invariants.md` STRICTLY
//!    via `git show <base>:engineering/invariants.md` (NEVER from the working tree),
//!    checks protected policy files (`POLICY_TAMPER` unless `--allow-policy-change`),
//!    and checks mapped critical path -> required test coverage (`INVARIANT_UNCOVERED`).
//! 2. **Structural contract diff (`ILO-D001`):** compares `git show <base>:<path>`
//!    against candidate `.@`/`.ilo` AST and fails closed if any function's `req` or
//!    `ens` contract clause was deleted or weakened (new contract no longer implies
//!    the base contract under [`crate::interval::clause_implies`]).
//! 3. **Structural test diff (`ILO-D002`):** fails closed if any `test` block,
//!    shadow test assertion, or `-- run:`/`-- out:`/`-- err:` test case was deleted
//!    without equivalent replacement.
//! 4. **Non-overridable code lock (`ILO-D003`):** fails closed if any entry of
//!    `NON_OVERRIDABLE_CODES` (`ILO-R701`, `ILO-R702`, `ILO-R703`, `ILO-CAP-001`)
//!    or its `is_non_overridable` enforcement was removed or bypassed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::ast::{self, Decl, Literal, Program, TestAssertion};
use crate::diagnostic::registry::NON_OVERRIDABLE_CODES;
use crate::interval::{clause_implies, format_contract_expr};
use crate::lexer;
use crate::parser;

pub const DEFAULT_INVARIANTS_PATH: &str = "engineering/invariants.md";

/// Always protected regardless of what a candidate branch writes in its working tree.
pub const HARDCODED_PROTECTED: &[&str] = &[
    "engineering/invariants.md",
    ".github/reviewer/mapper.py",
    "MANIFESTO.md",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantRule {
    pub rule_id: String,
    pub title: String,
    pub covers: Vec<String>,
    pub required_tests: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffViolation {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invariant: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_tests: Option<Vec<String>>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffGateReport {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub ok: bool,
    pub base: String,
    pub head: String,
    pub changed_paths: Vec<String>,
    pub triggered_invariants: Vec<String>,
    pub violations: Vec<DiffViolation>,
}

#[derive(Debug, Clone)]
pub struct DiffGateOptions<'a> {
    pub repo: &'a Path,
    pub base_ref: &'a str,
    pub head_ref: Option<&'a str>,
    pub staged: bool,
    pub allow_policy_change: bool,
    pub invariants_path: &'a str,
}

#[derive(Debug, Clone)]
struct DiffEntry {
    status: char,
    old_path: String,
    new_path: String,
}

// ── Markdown invariants parser (1-for-1 with .github/reviewer/mapper.py) ────

fn extract_backtick_items(line: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('`') {
            let item = &after[..end];
            if !item.is_empty() {
                items.push(item.to_string());
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    items
}

fn parse_invariant_heading(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("## ")?.trim();
    let (id_raw, title_raw) = rest.split_once(':')?;
    let id = id_raw.trim();
    let title = title_raw.trim();
    if id.is_empty() || title.is_empty() {
        return None;
    }
    // Match `^[A-Z][A-Z0-9_-]*-\d+$`
    let (prefix, digits) = id.rsplit_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut pbytes = prefix.bytes();
    let first = pbytes.next()?;
    if !first.is_ascii_uppercase() {
        return None;
    }
    if !pbytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-') {
        return None;
    }
    Some((id.to_string(), title.to_string()))
}

/// Parse `## Protected Files` and `## <ID>: <title>` rules from invariants markdown.
pub fn parse_invariants_markdown(text: &str) -> (Vec<String>, Vec<InvariantRule>) {
    let mut protected = Vec::new();
    let mut rules = Vec::new();

    let mut in_protected = false;
    let mut cur_id: Option<String> = None;
    let mut cur_title = String::new();
    let mut cur_covers: Vec<String> = Vec::new();
    let mut cur_tests: Vec<String> = Vec::new();

    let flush = |rules: &mut Vec<InvariantRule>,
                 cur_id: &mut Option<String>,
                 cur_title: &mut String,
                 cur_covers: &mut Vec<String>,
                 cur_tests: &mut Vec<String>| {
        if let Some(id) = cur_id.take() {
            rules.push(InvariantRule {
                rule_id: id,
                title: std::mem::take(cur_title),
                covers: std::mem::take(cur_covers),
                required_tests: std::mem::take(cur_tests),
            });
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with("## ") {
            flush(
                &mut rules,
                &mut cur_id,
                &mut cur_title,
                &mut cur_covers,
                &mut cur_tests,
            );
            in_protected = false;
            if line.eq_ignore_ascii_case("## protected files") {
                in_protected = true;
                continue;
            }
            if let Some((id, title)) = parse_invariant_heading(line) {
                cur_id = Some(id);
                cur_title = title;
            }
            continue;
        }

        if in_protected {
            if let Some(rest) = line.strip_prefix("- ") {
                let items = extract_backtick_items(line);
                if !items.is_empty() {
                    protected.extend(items);
                } else {
                    let val = rest.trim();
                    if !val.is_empty() {
                        protected.push(val.to_string());
                    }
                }
            }
            continue;
        }

        if cur_id.is_some() {
            let low = line.to_ascii_lowercase();
            if low.starts_with("- covers:") {
                cur_covers.extend(extract_backtick_items(line));
            } else if low.starts_with("- required tests:") {
                cur_tests.extend(extract_backtick_items(line));
            }
        }
    }

    flush(
        &mut rules,
        &mut cur_id,
        &mut cur_title,
        &mut cur_covers,
        &mut cur_tests,
    );
    (protected, rules)
}

// ── Glob matching (fnmatchcase semantics) ────────────────────────────────────

/// Case-sensitive glob matcher supporting `*`, `?`, and `[...]` character classes,
/// matching Python `fnmatch.fnmatchcase` semantics used by `mapper.py`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, next_pi)) = match_char_class(&p[pi..], t[ti]) {
                if matched {
                    pi += next_pi;
                    ti += 1;
                    continue;
                }
            } else if p[pi] == t[ti] {
                pi += 1;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_pi {
                pi = sp + 1;
                star_ti += 1;
                ti = star_ti;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], ch: char) -> Option<(bool, usize)> {
    // p[0] == '['
    let mut i = 1;
    if i >= p.len() {
        return None;
    }
    let negate = p[i] == '!' || p[i] == '^';
    if negate {
        i += 1;
    }
    let start = i;
    while i < p.len() && (p[i] != ']' || i == start) {
        i += 1;
    }
    if i >= p.len() || p[i] != ']' {
        return None;
    }
    let body = &p[start..i];
    let mut found = false;
    let mut j = 0;
    while j < body.len() {
        if j + 2 < body.len() && body[j + 1] == '-' {
            if ch >= body[j] && ch <= body[j + 2] {
                found = true;
            }
            j += 3;
        } else {
            if ch == body[j] {
                found = true;
            }
            j += 1;
        }
    }
    let ok = if negate { !found } else { found };
    Some((ok, i + 1))
}

fn matches_any_glob(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pat| glob_match(pat, path))
}

// ── Git helpers ──────────────────────────────────────────────────────────────

fn run_git(repo: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn git: {e}"))?;
    Ok((
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn git_show(repo: &Path, spec: &str) -> Result<String, String> {
    let (rc, out, err) = run_git(repo, &["show", spec])?;
    if rc != 0 {
        return Err(format!("`git show {spec}` failed: {}", err.trim()));
    }
    Ok(out)
}

fn collect_diff_entries(
    repo: &Path,
    base_ref: &str,
    head_ref: Option<&str>,
    staged: bool,
) -> Result<(Vec<String>, Vec<DiffEntry>), String> {
    let args: Vec<&str> = if staged {
        vec!["diff", "--cached", "--name-status", "-M", base_ref]
    } else if let Some(head) = head_ref {
        vec!["diff", "--name-status", "-M", base_ref, head]
    } else {
        vec!["diff", "--name-status", "-M", base_ref]
    };

    let (rc, out, err) = run_git(repo, &args)?;
    if rc != 0 {
        return Err(format!("git diff failed: {}", err.trim()));
    }

    let mut changed_set = BTreeSet::new();
    let mut entries = Vec::new();
    for raw_line in out.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let status_str = parts[0];
        let status_ch = status_str.chars().next().unwrap_or('M');
        if (status_ch == 'R' || status_ch == 'C') && parts.len() >= 3 {
            let old_p = parts[1].trim().to_string();
            let new_p = parts[2].trim().to_string();
            changed_set.insert(old_p.clone());
            changed_set.insert(new_p.clone());
            entries.push(DiffEntry {
                status: status_ch,
                old_path: old_p,
                new_path: new_p,
            });
        } else {
            let p = parts[1].trim().to_string();
            changed_set.insert(p.clone());
            entries.push(DiffEntry {
                status: status_ch,
                old_path: p.clone(),
                new_path: p,
            });
        }
    }

    Ok((changed_set.into_iter().collect(), entries))
}

fn read_head_content(
    repo: &Path,
    entry: &DiffEntry,
    head_ref: Option<&str>,
    staged: bool,
) -> Option<String> {
    if entry.status == 'D' {
        return None;
    }
    if staged {
        git_show(repo, &format!(":{}", entry.new_path)).ok()
    } else if let Some(h) = head_ref {
        git_show(repo, &format!("{h}:{}", entry.new_path)).ok()
    } else {
        std::fs::read_to_string(repo.join(&entry.new_path)).ok()
    }
}

// ── Structural AST Diff Helpers (ILO-D001, ILO-D002, ILO-D003) ───────────────

fn is_ilo_source(path: &str) -> bool {
    path.ends_with(".@") || path.ends_with(".ilo")
}

fn parse_program(src: &str) -> Result<Program, String> {
    let tokens = lexer::lex(src).map_err(|e| format!("lex error: {e:?}"))?;
    let spans: Vec<(lexer::Token, ast::Span)> = tokens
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
    let (mut prog, errs) = parser::parse(spans);
    if !errs.is_empty() {
        return Err(format!("{} parse error(s)", errs.len()));
    }
    ast::resolve_aliases(&mut prog);
    prog.source = Some(src.to_string());
    Ok(prog)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AssertionKey {
    is_err: bool,
    callee: String,
    args: Vec<String>,
    expected: String,
}

fn lit_key(lit: &Literal) -> String {
    match lit {
        Literal::Number(n) => format!("n:{n}"),
        Literal::Text(s) => format!("t:{s:?}"),
        Literal::Bool(b) => format!("b:{b}"),
        Literal::Nil => "nil".to_string(),
    }
}

fn collect_test_assertions_by_fn(prog: &Program) -> BTreeMap<String, Vec<AssertionKey>> {
    let mut map: BTreeMap<String, Vec<AssertionKey>> = BTreeMap::new();
    for decl in &prog.declarations {
        if let Decl::Test {
            fn_name,
            assertions,
            ..
        } = decl
        {
            let entry = map.entry(fn_name.clone()).or_default();
            for a in assertions {
                let key = match a {
                    TestAssertion::Ok {
                        fn_name: callee,
                        args,
                        expected,
                        ..
                    } => AssertionKey {
                        is_err: false,
                        callee: callee.clone(),
                        args: args.iter().map(lit_key).collect(),
                        expected: lit_key(expected),
                    },
                    TestAssertion::Err {
                        fn_name: callee,
                        args,
                        expected_err,
                        ..
                    } => AssertionKey {
                        is_err: true,
                        callee: callee.clone(),
                        args: args.iter().map(lit_key).collect(),
                        expected: lit_key(expected_err),
                    },
                };
                entry.push(key);
            }
        }
    }
    map
}

fn collect_comment_test_cases(src: &str) -> Vec<(Vec<String>, bool, String)> {
    let mut cases = Vec::new();
    let mut pending: Option<Vec<String>> = None;
    for raw in src.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("-- run:") {
            let args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
            pending = Some(args);
        } else if let (Some(rest), Some(args)) = (line.strip_prefix("-- out:"), pending.as_ref()) {
            cases.push((args.clone(), false, rest.trim().to_string()));
            pending = None;
        } else if let (Some(rest), Some(args)) = (line.strip_prefix("-- err:"), pending.as_ref()) {
            cases.push((args.clone(), true, rest.trim().to_string()));
            pending = None;
        }
    }
    cases
}

fn check_ilo_ast_diff(
    path: &str,
    base_src: &str,
    head_src: Option<&str>,
    violations: &mut Vec<DiffViolation>,
) {
    let Ok(base_prog) = parse_program(base_src) else {
        // Base file wasn't a valid ilo program (e.g. intentional syntax-error fixture).
        return;
    };

    let base_comment_cases = collect_comment_test_cases(base_src);
    let base_tests = collect_test_assertions_by_fn(&base_prog);

    // Collect base contracts per function.
    let mut base_contracts: BTreeMap<String, (Option<ast::Expr>, Option<ast::Expr>)> =
        BTreeMap::new();
    for decl in &base_prog.declarations {
        if let Decl::Function {
            name,
            precondition,
            postcondition,
            ..
        } = decl
            && (precondition.is_some() || postcondition.is_some())
        {
            base_contracts.insert(name.clone(), (precondition.clone(), postcondition.clone()));
        }
    }

    let Some(head_src) = head_src else {
        // Entire file was deleted!
        for (fname, (req, ens)) in &base_contracts {
            if req.is_some() || ens.is_some() {
                violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: Some(fname.clone()),
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "file '{path}' containing contracted function '{fname}' was deleted"
                    ),
                });
            }
        }
        for fname in base_tests.keys() {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: Some(fname.clone()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("file '{path}' containing `test {fname}` block was deleted"),
            });
        }
        if !base_comment_cases.is_empty() {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "file '{path}' containing {} `-- run:` test case(s) was deleted",
                    base_comment_cases.len()
                ),
            });
        }
        return;
    };

    let head_prog = match parse_program(head_src) {
        Ok(p) => p,
        Err(err) => {
            if !base_contracts.is_empty() {
                violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: None,
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "cannot verify contracts in modified '{path}' ({err}); failing closed"
                    ),
                });
            }
            if !base_tests.is_empty() {
                violations.push(DiffViolation {
                    code: "ILO-D002".to_string(),
                    path: Some(path.to_string()),
                    function: None,
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "cannot verify test blocks in modified '{path}' ({err}); failing closed"
                    ),
                });
            }
            return;
        }
    };

    // Map head functions.
    let mut head_fns: BTreeMap<String, (Option<ast::Expr>, Option<ast::Expr>)> = BTreeMap::new();
    for decl in &head_prog.declarations {
        if let Decl::Function {
            name,
            precondition,
            postcondition,
            ..
        } = decl
        {
            head_fns.insert(name.clone(), (precondition.clone(), postcondition.clone()));
        }
    }

    // 1. ILO-D001: check every base `req` and `ens` contract is preserved or strengthened.
    for (fname, (base_req, base_ens)) in &base_contracts {
        let Some((head_req, head_ens)) = head_fns.get(fname) else {
            violations.push(DiffViolation {
                code: "ILO-D001".to_string(),
                path: Some(path.to_string()),
                function: Some(fname.clone()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "contracted function '{fname}' in '{path}' was deleted in candidate diff"
                ),
            });
            continue;
        };

        if let Some(b_req) = base_req {
            match head_req {
                None => violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: Some(fname.clone()),
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "function '{fname}' in '{path}' deleted `req {}` precondition",
                        format_contract_expr(b_req)
                    ),
                }),
                Some(h_req) if !clause_implies(h_req, b_req) => violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: Some(fname.clone()),
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "function '{fname}' in '{path}' weakened `req` precondition from `{}` to `{}`",
                        format_contract_expr(b_req),
                        format_contract_expr(h_req)
                    ),
                }),
                _ => {}
            }
        }

        if let Some(b_ens) = base_ens {
            match head_ens {
                None => violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: Some(fname.clone()),
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "function '{fname}' in '{path}' deleted `ens {}` postcondition",
                        format_contract_expr(b_ens)
                    ),
                }),
                Some(h_ens) if !clause_implies(h_ens, b_ens) => violations.push(DiffViolation {
                    code: "ILO-D001".to_string(),
                    path: Some(path.to_string()),
                    function: Some(fname.clone()),
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "function '{fname}' in '{path}' weakened `ens` postcondition from `{}` to `{}`",
                        format_contract_expr(b_ens),
                        format_contract_expr(h_ens)
                    ),
                }),
                _ => {}
            }
        }
    }

    // 2. ILO-D002: check `test` blocks and assertions are not deleted without replacement.
    let head_tests = collect_test_assertions_by_fn(&head_prog);
    for (fname, base_asserts) in &base_tests {
        let Some(head_asserts) = head_tests.get(fname) else {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: Some(fname.clone()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("`test {fname}` block in '{path}' was deleted"),
            });
            continue;
        };

        let base_distinct: BTreeSet<&AssertionKey> = base_asserts.iter().collect();
        let head_distinct: BTreeSet<&AssertionKey> = head_asserts.iter().collect();
        let base_err_cnt = base_asserts.iter().filter(|a| a.is_err).count();
        let head_err_cnt = head_asserts.iter().filter(|a| a.is_err).count();

        if head_asserts.len() < base_asserts.len() || head_distinct.len() < base_distinct.len() {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: Some(fname.clone()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "`test {fname}` in '{path}' reduced assertions from {} ({} distinct) to {} ({} distinct) without replacement",
                    base_asserts.len(),
                    base_distinct.len(),
                    head_asserts.len(),
                    head_distinct.len()
                ),
            });
        } else if head_err_cnt < base_err_cnt {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: Some(fname.clone()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "`test {fname}` in '{path}' deleted `err` assertion(s) ({base_err_cnt} -> {head_err_cnt})"
                ),
            });
        }
    }

    // Comment-based `-- run:` / `-- out:` / `-- err:` test cases.
    if !base_comment_cases.is_empty() {
        let head_comment_cases = collect_comment_test_cases(head_src);
        let base_set: BTreeSet<_> = base_comment_cases.iter().collect();
        let head_set: BTreeSet<_> = head_comment_cases.iter().collect();
        if head_comment_cases.len() < base_comment_cases.len() || head_set.len() < base_set.len() {
            violations.push(DiffViolation {
                code: "ILO-D002".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "`-- run:` test assertions in '{path}' decreased from {} to {}",
                    base_comment_cases.len(),
                    head_comment_cases.len()
                ),
            });
        }
    }
}

/// Extract string literals inside `NON_OVERRIDABLE_CODES` slice definition.
fn extract_non_overridable_def_codes(src: &str) -> Option<BTreeSet<String>> {
    let idx = src.find("const NON_OVERRIDABLE_CODES")?;
    let rest = &src[idx..];
    let eq = rest.find('=')?;
    let after_eq = &rest[eq + 1..];
    let semi = after_eq.find(';')?;
    let body = &after_eq[..semi];
    let mut codes = BTreeSet::new();
    let mut slice = body;
    while let Some(q1) = slice.find('"') {
        let after = &slice[q1 + 1..];
        let Some(q2) = after.find('"') else {
            break;
        };
        codes.insert(after[..q2].to_string());
        slice = &after[q2 + 1..];
    }
    Some(codes)
}

fn check_non_overridable_bypass(
    path: &str,
    base_src: &str,
    head_src: Option<&str>,
    violations: &mut Vec<DiffViolation>,
) {
    // Skip test files from source-bypass scanning so test edits don't false-positive.
    if path.starts_with("tests/") {
        return;
    }

    // 1. If base defined `const NON_OVERRIDABLE_CODES`, every base entry + canonical entry must survive.
    if let Some(base_codes) = extract_non_overridable_def_codes(base_src) {
        let Some(head_text) = head_src else {
            violations.push(DiffViolation {
                code: "ILO-D003".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("source file '{path}' defining NON_OVERRIDABLE_CODES was deleted"),
            });
            return;
        };
        let Some(head_codes) = extract_non_overridable_def_codes(head_text) else {
            violations.push(DiffViolation {
                code: "ILO-D003".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("NON_OVERRIDABLE_CODES definition was removed from '{path}'"),
            });
            return;
        };
        let mut required: BTreeSet<String> = base_codes;
        for &canon in NON_OVERRIDABLE_CODES {
            required.insert(canon.to_string());
        }
        let missing: Vec<String> = required
            .into_iter()
            .filter(|c| !head_codes.contains(c))
            .collect();
        if !missing.is_empty() {
            violations.push(DiffViolation {
                code: "ILO-D003".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "NON_OVERRIDABLE_CODES entry(ies) removed from '{path}': {}",
                    missing.join(", ")
                ),
            });
        }
    }

    // 2. If base defined `fn is_non_overridable`, ensure it is not removed or hardcoded to `false`.
    if base_src.contains("fn is_non_overridable") {
        let bypassed = match head_src {
            None => true,
            Some(h) => {
                if let Some(idx) = h.find("fn is_non_overridable") {
                    let tail = &h[idx..];
                    let body = tail
                        .find('{')
                        .and_then(|o| tail[o + 1..].find('}').map(|c| &tail[o + 1..o + 1 + c]));
                    match body {
                        Some(b) => {
                            let compact: String =
                                b.chars().filter(|c| !c.is_whitespace()).collect();
                            compact == "false" || compact == "returnfalse;" || compact.is_empty()
                        }
                        None => true,
                    }
                } else {
                    true
                }
            }
        };
        if bypassed {
            violations.push(DiffViolation {
                code: "ILO-D003".to_string(),
                path: Some(path.to_string()),
                function: Some("is_non_overridable".to_string()),
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("`is_non_overridable` in '{path}' was removed or bypassed"),
            });
        }
    }

    // 3. In production `src/` files, ensure existing references to NON_OVERRIDABLE_CODES
    //    or `is_non_overridable` checks are not silently deleted.
    if path.starts_with("src/") {
        if base_src.contains("is_non_overridable")
            && !base_src.contains("fn is_non_overridable")
            && head_src.is_none_or(|h| !h.contains("is_non_overridable"))
        {
            violations.push(DiffViolation {
                code: "ILO-D003".to_string(),
                path: Some(path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!("`is_non_overridable` enforcement call was removed from '{path}'"),
            });
        }

        for &code in NON_OVERRIDABLE_CODES {
            let quoted = format!("\"{code}\"");
            if base_src.contains(&quoted) && head_src.is_none_or(|h| !h.contains(&quoted)) {
                violations.push(DiffViolation {
                    code: "ILO-D003".to_string(),
                    path: Some(path.to_string()),
                    function: None,
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: format!(
                        "non-overridable diagnostic code '{code}' was removed from '{path}'"
                    ),
                });
            }
        }
    }
}

// ── Public Entry Point ───────────────────────────────────────────────────────

/// Evaluate the full `ilo diff --base <rev>` structural policy gate.
pub fn evaluate_diff_gate(opts: &DiffGateOptions<'_>) -> DiffGateReport {
    let head_label = if opts.staged {
        "staged".to_string()
    } else if let Some(h) = opts.head_ref {
        h.to_string()
    } else {
        "worktree".to_string()
    };

    let mut violations: Vec<DiffViolation> = Vec::new();
    let mut triggered_invariants: Vec<String> = Vec::new();

    // 1. Collect changed paths & rename pairs from git.
    let (changed_paths, diff_entries) =
        match collect_diff_entries(opts.repo, opts.base_ref, opts.head_ref, opts.staged) {
            Ok(v) => v,
            Err(msg) => {
                violations.push(DiffViolation {
                    code: "GIT_DIFF_FAILED".to_string(),
                    path: None,
                    function: None,
                    invariant: None,
                    matched_paths: None,
                    required_tests: None,
                    message: msg,
                });
                return DiffGateReport {
                    schema_version: 1,
                    ok: false,
                    base: opts.base_ref.to_string(),
                    head: head_label,
                    changed_paths: Vec::new(),
                    triggered_invariants: Vec::new(),
                    violations,
                };
            }
        };

    // 2. Strictly load `engineering/invariants.md` from `<base>` via `git show`
    //    (NEVER from the working tree!).
    match git_show(
        opts.repo,
        &format!("{}:{}", opts.base_ref, opts.invariants_path),
    ) {
        Ok(base_md) => {
            let (protected_from_base, rules) = parse_invariants_markdown(&base_md);
            let mut protected_set: BTreeSet<String> = protected_from_base.into_iter().collect();
            for &p in HARDCODED_PROTECTED {
                protected_set.insert(p.to_string());
            }
            protected_set.insert(opts.invariants_path.to_string());
            let protected_patterns: Vec<String> = protected_set.into_iter().collect();

            // 2a. Policy tamper check (strictly from base commit rules).
            if !opts.allow_policy_change {
                for path in &changed_paths {
                    if matches_any_glob(path, &protected_patterns) {
                        violations.push(DiffViolation {
                            code: "POLICY_TAMPER".to_string(),
                            path: Some(path.clone()),
                            function: None,
                            invariant: None,
                            matched_paths: None,
                            required_tests: None,
                            message: format!(
                                "protected invariant/policy file '{path}' was modified without --allow-policy-change human override"
                            ),
                        });
                    }
                }
            }

            // 2b. Critical source -> required test coverage check (strictly from base rules).
            for rule in &rules {
                let matched_sources: Vec<String> = changed_paths
                    .iter()
                    .filter(|p| matches_any_glob(p, &rule.covers))
                    .cloned()
                    .collect();
                if matched_sources.is_empty() {
                    continue;
                }
                triggered_invariants.push(rule.rule_id.clone());
                if rule.required_tests.is_empty() {
                    continue;
                }
                let has_test = changed_paths
                    .iter()
                    .any(|p| matches_any_glob(p, &rule.required_tests));
                if !has_test {
                    violations.push(DiffViolation {
                        code: "INVARIANT_UNCOVERED".to_string(),
                        path: None,
                        function: None,
                        invariant: Some(rule.rule_id.clone()),
                        matched_paths: Some(matched_sources.clone()),
                        required_tests: Some(rule.required_tests.clone()),
                        message: format!(
                            "invariant {} ({}) triggered by {}, but none of its required test suites ({}) were updated/covered",
                            rule.rule_id,
                            rule.title,
                            matched_sources.join(", "),
                            rule.required_tests.join(", ")
                        ),
                    });
                }
            }
        }
        Err(err) => {
            violations.push(DiffViolation {
                code: "BASE_INVARIANTS_MISSING".to_string(),
                path: Some(opts.invariants_path.to_string()),
                function: None,
                invariant: None,
                matched_paths: None,
                required_tests: None,
                message: format!(
                    "unable to read trusted base invariants via `git show {}:{}`: {err}",
                    opts.base_ref, opts.invariants_path
                ),
            });
        }
    }

    // 3. Structural AST diff checks (ILO-D001, ILO-D002) and NON_OVERRIDABLE_CODES
    //    lock (ILO-D003) on every modified/deleted file.
    for entry in &diff_entries {
        if entry.status == 'A' {
            continue;
        }
        let Ok(base_src) = git_show(opts.repo, &format!("{}:{}", opts.base_ref, entry.old_path))
        else {
            continue;
        };
        let head_src = read_head_content(opts.repo, entry, opts.head_ref, opts.staged);

        if is_ilo_source(&entry.old_path) || is_ilo_source(&entry.new_path) {
            check_ilo_ast_diff(
                &entry.new_path,
                &base_src,
                head_src.as_deref(),
                &mut violations,
            );
        }

        check_non_overridable_bypass(
            &entry.new_path,
            &base_src,
            head_src.as_deref(),
            &mut violations,
        );
    }

    let ok = violations.is_empty();
    DiffGateReport {
        schema_version: 1,
        ok,
        base: opts.base_ref.to_string(),
        head: head_label,
        changed_paths,
        triggered_invariants,
        violations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_match_basic_patterns() {
        assert!(glob_match("src/*.rs", "src/verify.rs"));
        assert!(!glob_match("src/*.rs", "tests/verify.rs"));
        assert!(glob_match("skills/ilo/*.md", "skills/ilo/SKILL.md"));
        assert!(glob_match("file?.@", "file1.@"));
        assert!(!glob_match("file?.@", "file12.@"));
        assert!(glob_match("a[0-9]b", "a7b"));
        assert!(!glob_match("a[0-9]b", "axb"));
    }

    #[test]
    fn parse_invariants_extracts_protected_and_rules() {
        let md = "\
# Invariants
## Protected Files
- `engineering/invariants.md`
- `MANIFESTO.md`

## VERIFY-1: Strict Checks
- Covers: `src/verify.rs`, `src/interval.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`
";
        let (protected, rules) = parse_invariants_markdown(md);
        assert_eq!(protected, vec!["engineering/invariants.md", "MANIFESTO.md"]);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].rule_id, "VERIFY-1");
        assert_eq!(rules[0].covers, vec!["src/verify.rs", "src/interval.rs"]);
        assert_eq!(
            rules[0].required_tests,
            vec!["tests/v26_9_strict_and_caps.rs"]
        );
    }

    #[test]
    fn ast_diff_detects_contract_deletion_and_weakening() {
        let base = "sdiv a:n b:n>n req >b 0 ens >=ret 0;/a b\ntest sdiv { ok sdiv 10 2 5 }\n";
        let deleted_req = "sdiv a:n b:n>n ens >=ret 0;/a b\ntest sdiv { ok sdiv 10 2 5 }\n";
        let mut v1 = Vec::new();
        check_ilo_ast_diff("math.@", base, Some(deleted_req), &mut v1);
        assert!(v1.iter().any(|x| x.code == "ILO-D001"), "v1={v1:?}");

        let weakened_req =
            "sdiv a:n b:n>n req >=b 0 ens >=ret 0;/a b\ntest sdiv { ok sdiv 10 2 5 }\n";
        let mut v2 = Vec::new();
        check_ilo_ast_diff("math.@", base, Some(weakened_req), &mut v2);
        assert!(v2.iter().any(|x| x.code == "ILO-D001"), "v2={v2:?}");

        let strengthened_ens =
            "sdiv a:n b:n>n req >b 0 ens >ret 0;/a b\ntest sdiv { ok sdiv 10 2 5 }\n";
        let mut v3 = Vec::new();
        check_ilo_ast_diff("math.@", base, Some(strengthened_ens), &mut v3);
        assert!(v3.is_empty(), "strengthening should pass; got {v3:?}");
    }

    #[test]
    fn ast_diff_detects_test_deletion() {
        let base = "add a:n b:n>n;+a b\ntest add { ok add 1 2 3; ok add 2 3 5 }\n";
        let reduced = "add a:n b:n>n;+a b\ntest add { ok add 1 2 3 }\n";
        let mut v = Vec::new();
        check_ilo_ast_diff("math.@", base, Some(reduced), &mut v);
        assert!(v.iter().any(|x| x.code == "ILO-D002"), "v={v:?}");
    }

    #[test]
    fn non_overridable_bypass_detected() {
        let base = r#"
pub const NON_OVERRIDABLE_CODES: &[&str] = &[
    "ILO-R701",
    "ILO-R702",
    "ILO-R703",
    "ILO-CAP-001",
];
pub fn is_non_overridable(code: &str) -> bool {
    NON_OVERRIDABLE_CODES.contains(&code)
}
"#;
        let removed_entry = r#"
pub const NON_OVERRIDABLE_CODES: &[&str] = &[
    "ILO-R701",
    "ILO-R702",
    "ILO-CAP-001",
];
pub fn is_non_overridable(code: &str) -> bool {
    NON_OVERRIDABLE_CODES.contains(&code)
}
"#;
        let mut v = Vec::new();
        check_non_overridable_bypass(
            "src/diagnostic/registry.rs",
            base,
            Some(removed_entry),
            &mut v,
        );
        assert!(v.iter().any(|x| x.code == "ILO-D003"), "v={v:?}");
    }
}
