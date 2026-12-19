//! CI-executed Markdown doc-test runner (`ilo test --doc <file.md>`).
//!
//! Extracts fenced ```` ```ilo ```` and ```` ```@ ```` code blocks from Markdown
//! files, executes `ilo check` (and `ilo run` when the block defines a runnable
//! zero-arg `main` or top-level script statements like `prnt`), verifies
//! `compile_fail` blocks fail closed, and reports either structured JSON or a
//! concise plain-text summary.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;

use crate::{ast, lexer, parser};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocBlockKind {
    Normal,
    CheckOnly,
    CompileFail,
    Ignore,
}

#[derive(Debug, Clone)]
pub struct DocBlock {
    pub file: PathBuf,
    pub start_line: usize,
    pub kind: DocBlockKind,
    pub code: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocBlockOutcome {
    pub file: String,
    pub line: usize,
    pub kind: DocBlockKind,
    pub status: &'static str, // "pass" | "fail" | "skip"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocTestReport {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub results: Vec<DocBlockOutcome>,
}

/// Extract fenced `ilo` / `@` code blocks from Markdown text.
pub fn extract_doc_blocks(file: &Path, markdown: &str) -> Vec<DocBlock> {
    let mut blocks = Vec::new();
    let mut in_fence: Option<(usize, usize, DocBlockKind, String)> = None;

    for (idx, raw_line) in markdown.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim_start();

        if let Some((fence_len, start_line, kind, ref mut buf)) = in_fence {
            // Closing fence: at least `fence_len` backticks and nothing else but whitespace.
            let bt_count = trimmed.bytes().take_while(|&b| b == b'`').count();
            if bt_count >= fence_len && trimmed[bt_count..].trim().is_empty() {
                let code = std::mem::take(buf);
                blocks.push(DocBlock {
                    file: file.to_path_buf(),
                    start_line,
                    kind,
                    code,
                });
                in_fence = None;
            } else {
                buf.push_str(raw_line);
                buf.push('\n');
            }
            continue;
        }

        let bt_count = trimmed.bytes().take_while(|&b| b == b'`').count();
        if bt_count >= 3 {
            let info = trimmed[bt_count..].trim();
            let mut parts = info
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty());
            let Some(lang) = parts.next() else {
                continue;
            };
            if !lang.eq_ignore_ascii_case("ilo") && lang != "@" {
                continue;
            }
            let mut kind = DocBlockKind::Normal;
            for tag in parts {
                match tag.to_ascii_lowercase().as_str() {
                    "ignore" | "skip" | "no_run" => {
                        kind = DocBlockKind::Ignore;
                        break;
                    }
                    "compile_fail" | "fail" => {
                        kind = DocBlockKind::CompileFail;
                    }
                    "check_only" | "no_exec" => {
                        kind = DocBlockKind::CheckOnly;
                    }
                    _ => {}
                }
            }
            in_fence = Some((bt_count, line_no + 1, kind, String::new()));
        }
    }

    blocks
}

/// True if `code` parses into a program with a zero-argument `main` function
/// (either explicit `main>...` with 0 params or script-mode top-level statements
/// such as `prnt ...` that auto-wrap into `main`).
fn has_runnable_zero_arg_main(code: &str) -> bool {
    let Ok(tokens) = lexer::lex(code) else {
        return false;
    };
    let token_spans: Vec<(lexer::Token, ast::Span)> = tokens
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
    let (program, errors) = parser::parse(token_spans);
    if !errors.is_empty() {
        return false;
    }
    program.declarations.iter().any(|d| {
        matches!(
            d,
            ast::Decl::Function { name, params, .. } if name == "main" && params.is_empty()
        )
    })
}

fn collect_markdown_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("no such file or directory: {}", path.display()));
    }
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            if p.is_dir() {
                walk(&p, out)?;
            } else if p.extension().is_some_and(|e| e == "md") {
                out.push(p);
            }
        }
        Ok(())
    }
    walk(path, out).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    out.sort();
    Ok(())
}

/// Execute all doc-test blocks in `target_path` (single `.md` file or directory)
/// using `ilo_exe` as the checker/runner binary.
pub fn run_doc_tests(target_path: &Path, ilo_exe: &Path) -> Result<DocTestReport, String> {
    let mut files = Vec::new();
    collect_markdown_files(target_path, &mut files)?;

    let tmp_dir = tempfile::TempDir::new()
        .map_err(|e| format!("failed to create temp dir for doc tests: {e}"))?;

    let mut total = 0usize;
    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;
    let mut results = Vec::new();

    for file in files {
        let md = std::fs::read_to_string(&file)
            .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
        let blocks = extract_doc_blocks(&file, &md);

        for (i, block) in blocks.into_iter().enumerate() {
            let file_display = block.file.display().to_string();
            if block.kind == DocBlockKind::Ignore {
                skipped += 1;
                results.push(DocBlockOutcome {
                    file: file_display,
                    line: block.start_line,
                    kind: block.kind,
                    status: "skip",
                    error: None,
                });
                continue;
            }

            total += 1;
            let snippet_path = tmp_dir
                .path()
                .join(format!("doc_L{}_{}.@", block.start_line, i));
            std::fs::write(&snippet_path, &block.code)
                .map_err(|e| format!("failed to write temp doc snippet: {e}"))?;

            let check_out = Command::new(ilo_exe)
                .args(["check", snippet_path.to_str().unwrap_or("")])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("failed to spawn ilo check: {e}"))?;

            let check_ok = check_out.status.success();
            let check_stderr = String::from_utf8_lossy(&check_out.stderr)
                .trim()
                .to_string();

            if block.kind == DocBlockKind::CompileFail {
                if !check_ok {
                    passed += 1;
                    results.push(DocBlockOutcome {
                        file: file_display,
                        line: block.start_line,
                        kind: block.kind,
                        status: "pass",
                        error: None,
                    });
                } else {
                    failed += 1;
                    results.push(DocBlockOutcome {
                        file: file_display,
                        line: block.start_line,
                        kind: block.kind,
                        status: "fail",
                        error: Some(
                            "expected `compile_fail` block to fail `ilo check`, but it passed"
                                .to_string(),
                        ),
                    });
                }
                continue;
            }

            if !check_ok {
                failed += 1;
                results.push(DocBlockOutcome {
                    file: file_display,
                    line: block.start_line,
                    kind: block.kind,
                    status: "fail",
                    error: Some(if check_stderr.is_empty() {
                        format!(
                            "ilo check exited with {}",
                            check_out.status.code().unwrap_or(-1)
                        )
                    } else {
                        check_stderr
                    }),
                });
                continue;
            }

            // If Normal and runnable zero-arg main / top-level statements exist, run it.
            if block.kind == DocBlockKind::Normal && has_runnable_zero_arg_main(&block.code) {
                let run_out = Command::new(ilo_exe)
                    .args([
                        "run",
                        "--max-runtime",
                        "5",
                        snippet_path.to_str().unwrap_or(""),
                    ])
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| format!("failed to spawn ilo run: {e}"))?;
                if !run_out.status.success() {
                    let run_stderr = String::from_utf8_lossy(&run_out.stderr).trim().to_string();
                    failed += 1;
                    results.push(DocBlockOutcome {
                        file: file_display,
                        line: block.start_line,
                        kind: block.kind,
                        status: "fail",
                        error: Some(if run_stderr.is_empty() {
                            format!(
                                "ilo run exited with {}",
                                run_out.status.code().unwrap_or(-1)
                            )
                        } else {
                            run_stderr
                        }),
                    });
                    continue;
                }
            }

            passed += 1;
            results.push(DocBlockOutcome {
                file: file_display,
                line: block.start_line,
                kind: block.kind,
                status: "pass",
                error: None,
            });
        }
    }

    Ok(DocTestReport {
        schema_version: 1,
        total,
        passed,
        failed,
        skipped,
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_handles_ilo_at_ignore_and_compile_fail() {
        let md = "\
# Demo

```ilo
add a:n b:n>n;+a b
```

```@
prnt +1 2
```

```ilo ignore
broken syntax here
```

```ilo compile_fail
f>n;\"wrong\"
```

```bash
echo not ilo
```
";
        let blocks = extract_doc_blocks(Path::new("demo.md"), md);
        assert_eq!(blocks.len(), 4);
        assert_eq!(blocks[0].kind, DocBlockKind::Normal);
        assert_eq!(blocks[0].start_line, 4);
        assert_eq!(blocks[1].kind, DocBlockKind::Normal);
        assert_eq!(blocks[2].kind, DocBlockKind::Ignore);
        assert_eq!(blocks[3].kind, DocBlockKind::CompileFail);
    }
}
