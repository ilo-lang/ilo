# ilo Critical Invariants Registry

This file is the authoritative, base-commit-trusted invariant map enforced by
`.github/reviewer/mapper.py` during CI and automated PR review.

Changes to protected policy files below require explicit human review override
(`--allow-policy-change`). Automated agents must never weaken, delete, or bypass
rules in this file.

## Protected Files

- `engineering/invariants.md`
- `.github/reviewer/mapper.py`
- `MANIFESTO.md`

## VERIFY-1: Blocking Static Verification Under `--strict`

- Covers: `src/verify.rs`, `src/diagnostic/registry.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`, `tests/cli_verbs.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs), [cli_verbs.rs](../tests/cli_verbs.rs)

Under `--strict` on both `ilo check` and `ilo run`, static contract violations
(`ILO-W030` for `req`/`ens`), undeclared effect sigils (`ILO-W051`), unhandled
`R` (Result) error values (`ILO-W060`), and discarded-mutation warnings
(`ILO-T032`/`ILO-T033`) must fail closed with a non-zero exit code before any
user code executes. Every emitted diagnostic code must be registered in
`src/diagnostic/registry.rs` within a documented namespace range.

## CAP-1: Fail-Closed Runtime Capability Enforcement

- Covers: `src/caps.rs`, `src/builtins.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`, `tests/capability_flags.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs), [capability_flags.rs](../tests/capability_flags.rs)

Passing `--sandbox` or any `--allow-*` flag activates fail-closed capability
sandboxing: every unmentioned dimension (filesystem read/write, env, HTTP/net,
process run, stdin I/O) defaults to deny-all. All VM, interpreter, and
tree-bridge builtin dispatch paths (`rd`, `rdl`, `rdjl`, `wr`, `wrl`, `env`,
`env-or`, `env-all`, `get`, `pst`, `rdin`, `rdinl`, `for-line`, `run`) must
enforce active `Caps` before performing side effects.

## GUARD-1: Deterministic Execution Step & Resource Budgets

- Covers: `src/runtime_guard.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs)

`--max-steps <n>` aborts execution deterministically with `ILO-R018` across VM
and tree-interpreter loops (bypassing JIT when active). `--max-runtime`
(`ILO-R016`) and `--max-output-bytes` (`ILO-R017`) remain active and fail
closed on runaway loops.

## RECEIPT-1: External-Key HMAC Receipts & Trust Boundary

- Covers: `src/receipt.rs`
- Required tests: `tests/v26_9_receipts.rs`, `tests/v26_10_cross_engine_receipts.rs`
- Verified by: [v26_9_receipts.rs](../tests/v26_9_receipts.rs), [v26_10_cross_engine_receipts.rs](../tests/v26_10_cross_engine_receipts.rs)

`ilo check --receipt` and `ilo receipt verify` must refuse fail-closed
(`ILO-R701`) any HMAC key path residing inside the target source directory or
an enclosing git repository root. Auto-generated default keys (`~/.ilo/receipt.key`)
must use `0600` permissions, never leak into `receipt.json` or logs, and verify
source SHA-256, canonical AST artefact SHA-256, shadow test digest, policy
digest, HMAC-bound `engines_verified`, and constant-time HMAC-SHA256 (`ILO-R702`
on any tamper or wrong key), while remaining backward compatible with v26.9
receipts.

## ORACLE-1: Cross-Engine Dual-Oracle Verification (`--cross-engine` / `ILO-R703`)

- Covers: `src/cross_engine.rs`, `src/receipt.rs`, `src/diagnostic/registry.rs`
- Required tests: `tests/v26_10_cross_engine_receipts.rs`
- Verified by: [v26_10_cross_engine_receipts.rs](../tests/v26_10_cross_engine_receipts.rs)

`ilo check --cross-engine` must evaluate every shadow `test` block across both
the tree interpreter (`interp`) and bytecode VM (`vm`), plus Cranelift JIT
(`jit`) when compiled and eligible, comparing exact pass/fail outcomes,
returned `Value`s, and runtime error tags fail-closed. Any divergence must exit
non-zero, emit a structured JSON `ILO-R703` (`engine-disagreement`) diagnostic
with the exact diff and test name, and refuse to mint a verification receipt.

## MCP-1: Zero-Docker `ilo_sandbox_run` MCP Sandbox & Receipt Boundary

- Covers: `src/mcp_sandbox.rs`
- Required tests: `tests/v26_10_mcp_sandbox.rs`
- Verified by: [v26_10_mcp_sandbox.rs](../tests/v26_10_mcp_sandbox.rs)

`ilo mcp` must advertise and serve `ilo_sandbox_run` over stdio JSON-RPC 2.0
using isolated child subprocesses (zero Docker) with `--sandbox` always active
(all `allow_*` capabilities default `false`), `--strict` default `true`,
deterministic `--max-steps` budget (default `100000`, `ILO-R018` fail-closed),
optional `--cross-engine` shadow tests, `#observe` capture, and external-key
HMAC receipt generation refusing in-project `key_path` fail-closed (`ILO-R701`).

## OBS-1: CLI-Visible `#observe` & CI-Executed Doc Tests

- Covers: `src/doc_test.rs`, `compact-spec.md`
- Required tests: `tests/v26_9_observe_and_doctest.rs`
- Verified by: [v26_9_observe_and_doctest.rs](../tests/v26_9_observe_and_doctest.rs)

`#observe` must evaluate its expression transparently and emit structured
`{"kind":"observe","label":...,"value":...,"line":...}` records in `--json`
mode for both `ilo run --json` and `ilo check --json` shadow tests.
`ilo test --doc` must extract and execute fenced `ilo`/`@` blocks from Markdown
files and exit non-zero on any failure.

## SKILL-1: Embedded Agent Skills & Anti-Shortcut Contract

- Covers: `skills/ilo/SKILL.md`, `skills/ilo/*.md`
- Required tests: `tests/skill_md.rs`, `tests/v26_9_observe_and_doctest.rs`
- Verified by: [skill_md.rs](../tests/skill_md.rs), [v26_9_observe_and_doctest.rs](../tests/v26_9_observe_and_doctest.rs)

`skills/ilo/SKILL.md` must stay under the bootstrap byte cap, preserve valid
frontmatter and script links, keep all runnable `ilo` fenced examples passing
`ilo test --doc`, and enforce the anti-shortcut rules against weakening
contracts, deleting shadow tests, disabling `--strict`, or storing receipt keys
inside project directories.

## MANIFESTO-1: Language Principles & Invariant Governance

- Covers: `MANIFESTO.md`
- Required tests: `tests/v26_9_strict_and_caps.rs`, `tests/skill_md.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs), [skill_md.rs](../tests/skill_md.rs)

Changes to `MANIFESTO.md` require explicit human review override
(`--allow-policy-change`) and must preserve consistency with the verifier,
sandbox, and skill surface.
