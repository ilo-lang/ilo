---
name: ilo
description: "Write, run, debug, and explain programs in ilo, a token-optimised, capability-sandboxed programming language for AI agents. Use when writing .@ code, running verified sandbox scripts via ilo mcp, or converting logic into ilo."
license: MIT
compatibility: Requires the ilo binary (installed via GitHub releases, crates.io, or npm @danieljohnmorris/ilo-lang).
allowed-tools: Bash Read Write Edit
metadata:
  argument-hint: "[task or code description]"
---

# ilo Programming Language

## Setup

Ensure `ilo` is installed and up to date: `scripts/ensure-ilo.sh` (installs or updates via GitHub releases / npm).

## Bootstrap pointer

This file is a thin bootstrap (`<= 3,500` tokens). Rich, version-matched slices are served directly by the installed binary (`ilo -ai` prints the compact `<2k`-token spec):

1. List modules: `ilo skill list --json`
2. Load only needed slices (typical 1–2): `ilo skill get <name>`
3. Structured output everywhere: `-j` / `--json` (`{"schemaVersion": 1, ...}`).

## Available skills
- `ilo-language` — syntax, types, guards, match, pipes, records, Results.
- `ilo-language-records` — record declarations, field access, destructuring, updates.
- `ilo-builtins-core` — `len str num trm`, lists, HOFs (`map flt fld`), maps.
- `ilo-builtins-math` — arithmetic, trig, constants (`pi tau e`), stats, random.
- `ilo-builtins-io` — file read/write, HTTP, JSON, path ops, env, time, process.
- `ilo-builtins-text` — strings, regex, `fmt`/`fmt2`, CSV/TSV, dates (`dtfmt`, `dtparse`, `dtparse-rel`), calendar.
- `ilo-errors` — `ILO-XXXX` lex / parse / type / runtime codes with one-line fixes.
- `ilo-tools` — declaring external MCP and HTTP tools.
- `ilo-engines` — register VM (default), Cranelift JIT (`--jit`), AOT (`ilo build`), and `--cross-engine` oracle.
- `ilo-agent` — integrating `ilo` into agent loops and output contracts.
- `ilo-examples` — curated index of runnable `examples/*.@` patterns.
- `ilo-edit-loop` — JSON diagnostics, `ilo fix --write`, and repair workflow.

## High-signal gotchas

- **Script mode (no `main>_;` needed):** Bare top-level statements wrap into `main`. Put top-level calls on their own line (never glued onto a function's line with `;`, which causes `ILO-V500`). Under `--strict`, `main` must declare any effect sigils (`/fs`, `/http`, `/io`, `/net`, `/time`, `/rand`).
- **Spacing:** Separate every token with whitespace (`90 "A"`, `) 2`, `} rs`). Inside brace lambdas add a space after `>`: `{x> >x 0}` (not `{x>>x 0}`).
- **Text ops:** `+ a b` joins two strings; `fmt "x={} y={}" x y` formats templates; `cat xs sep` joins a list of strings.
- **No tuple type:** `zip xs ys` returns `L (L T)` — index with `at pair 0` / `at pair 1`.
- **Null safety (`O T`):** Nullable `O T` cannot flow silently into `T` — unwrap explicitly with `?? opt default`, `?`, or `!`/`!!`.
- **Naming & `ILO-P011`:** Identifiers are `[a-z][a-z0-9]*(-[a-z0-9]+)*`. Lexer keywords (`fn def let var const if return true false nil type tool use wh ret brk cnt defer errdefer`) fail with `ILO-P011`; builtin names shadow in value position, and 1-char `e` is Euler's constant (use `err`/`evt`/`elem` instead). Prefer 4+ char single-word locals (`total`, `rows`, `count`, `result`).
- **No borrow checker:** Values are RC-managed; no `&`, `&mut`, or lifetimes.
- **`jpth` is dot-path:** `jpth body "user.addresses.0.city"` (no leading `$`, `*`, or `[...]`).
- **Streaming stdin:** Use `for-line "stdin"` for unbounded streams instead of `rdinl`:

```ilo
main>n /io;n=0;@line (for-line "stdin"){prnt line;n=+ n 1};n
```

## Verification, sandbox, receipts, `#observe`, and MCP

- **Blocking `--strict`:** Fails closed on `ILO-W030` (`req`/`ens`), `ILO-W051` (undeclared `/http /fs /io /net /time /rand` effects, including `main` and HOF/closure calls), and `ILO-W060` (unhandled `R` Result values — printing `r` does not handle `^e`).
- **Fail-closed `--sandbox`:** Passing `--sandbox` or any `--allow-*` flag (`--allow-fs`, `--allow-read`, `--allow-write`, `--allow-env`, `--allow-http`, `--allow-net`, `--allow-io`, `--allow-run`) denies all unmentioned capabilities across VM, interpreter, and tree-bridge builtins (including `lsd`, `rdjl`, `get-to`, `pst-to`, `spawn`), canonicalizes paths against `..`/symlink escapes, checks HTTP redirects, and aborts runaway loops via `--max-steps <n>` (`ILO-R018`). Works on both `ilo run` and bare `ilo file.@`.
- **Cross-engine dual-oracle (`--cross-engine` / `ILO-R703`):** Runs every shadow `test` block independently across `interp`, `vm`, and eligible `jit`, rejecting any divergence with structured diff `ILO-R703` and binding `engines_verified` into the HMAC receipt.
- **External-key HMAC receipts:** `ilo check <file.@> --strict --sandbox [--cross-engine] --receipt receipt.json` signs source SHA-256, AST digest, transitive `use`-import digest, test digest, policy digest, `engines_verified`, and optional runtime `stdout`/`#observe` digests. Verify with `ilo receipt verify receipt.json`. Keys resolve `--key` > `$ILO_RECEIPT_KEY` > `~/.ilo/receipt.key` (`0600`) and MUST live outside the project/git repo (`ILO-R701`).
- **CLI-visible `#observe`:** Emits `{"kind":"observe","label":...,"value":...,"line":...}` in `--json` output:

```ilo
step x:n>n;v=#observe "doubled" *x 2;+v 1
test step { ok step 5 11 }
```

- **Doc tests:** `ilo test --doc <file.md> [--json]` verifies fenced `ilo` / `@` blocks (`ignore` / `compile_fail` supported).
- **Zero-Docker `ilo mcp` (`ilo_sandbox_run`):** Exposes `check` (JSON), `run` (sandboxed by default), `explain`, `fix`, `skill`, and `ilo_sandbox_run` (`sandbox=true`, `strict=true`, `max_steps=100000`, `#observe`, external-key HMAC receipts bound to `stdout` + observations).

## Anti-Shortcut Rules

1. **Never weaken or delete `req` / `ens` contracts** to silence `ILO-W030`.
2. **Never delete, comment out, or weaken shadow `test` blocks** to pass `ilo check` or mint a receipt.
3. **Never disable `--strict`** or omit effect sigils to bypass `ILO-W051` / `ILO-W060`.
4. **Never store or point HMAC keys inside the project or git repo** (`ILO-R701`).
5. **Never widen `--sandbox` with blanket `*` wildcards** when a narrower path/host/var allowlist works, and never edit `engineering/invariants.md` or `.github/reviewer/mapper.py` to evade base-commit invariant gates.
