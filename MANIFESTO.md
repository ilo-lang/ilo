# The ilo Manifesto (v2 — December 2026)

## The Audience Is Not Human

Programming languages were designed for people reading left-to-right, tracking indentation, and relying on ambient machine state. AI agents do not work that way. They pay for every token they read, think, emit, and retry — and they operate in environments where an unchecked shell script can exfiltrate secrets, dump 100,000 tokens of raw logs into context, or silently bypass tests.

`ilo` is a minimal, fail-closed, verified action space for AI agents.

## The Metric: Weighted 6-Term Total Agent Cost

Manifesto v1 tracked a five-term sum (`spec + generation + context + error feedback + retries`). Empirical testing in late 2026 proved that equation missed the two largest real costs in modern agent loops: **hidden reasoning tokens (`T6`)** and **raw tool outputs (`T3`)**.

On `simple-function`, a frontier reasoning model spent **95.1% of its completion budget on hidden thinking tokens** (`4,040` thinking tokens vs `143` visible code tokens). Meanwhile, dumping raw 200 KB JSON APIs and 5,000-line logs into an agent's context burns `50,000–170,000` tokens per turn and degrades downstream accuracy.

Every design decision in `ilo 2.0` is judged against the weighted six-term cost equation:

```
Total Cost = w1*T1(spec/prefix)
           + w2*T2(context reads)
           + w3*T3(tool outputs)
           + w4*T4(retries/replay)
           + w5*T5(visible emitted tokens)
           + w6*T6(thinking / reasoning tokens)
```

Reporting rules:
- Always report `T6` (`thinking_tokens` / `reasoning_tokens`) separately from `T5` (visible emitted code). Never conflate them.
- Always report `pass@1`, final pass rate, wall-clock latency (ms), and cached vs billed totals on the exact same model for every baseline.
- If a feature raises total cost or weakens verification without a measured win, cut it.

## What Empirical Evidence Disproved (v1 Walkbacks)

Honest science means retiring ideas that lost to measurement:

1. **Constrained decoding / grammar masking (`src/constrain.rs` deleted).** Across local GBNF and direct `.@` pushdown masking trials, logit masks regressed every tested arm (both untrained and LoRA-tuned) by choking syntax recovery and adding latency. Syntax correctness belongs in weight-native specialists and fast `<10 ms` compiler feedback, not token masks.
2. **"Anti-English" novelty for untrained models.** Single-character sigils and prefix notation save visible output tokens (`T5`) once a model knows the grammar in its weights, as proven by zero-spec LoRA specialists. On *untrained* reasoning models, however, unfamiliar syntax inflates `T6` thinking tokens and `T1` spec loading. `ilo` stops pretending zero-shot frontier models love unfamiliar syntax: `.@` earns its keep via fine-tuned specialist weights and verified runtime execution.
3. **Stubbed multi-target sprawl.** Half-built WASM, Zero 0.1.2, LLVM JIT, JS codegen, HIR, and HTTP daemon stubs bloated the compiler and widened the attack surface. `ilo 2.0` keeps only what is tested and real: the register bytecode VM (default), Cranelift JIT/AOT (`--jit`, `ilo build`), the tree interpreter oracle (`--cross-engine`), and `--py` transpile.

## The Seven Principles

### 1. Token-Conservative (Across All Six Terms)

Optimise end-to-end agent cost across `T1`–`T6`, not line length alone.

- **Hard spec budget cap:** The full bootstrap spec (`ai.txt` / `compact-spec.md`) is locked at **`<= 3,000` `cl100k_base` tokens** (enforced at build time in `build.rs` and CI; currently ~1,509 tokens). `skills/ilo/SKILL.md` is locked at **`<= 3,500` tokens** (~1,822 tokens).
- **Compact wire syntax:** Positional arguments, prefix operators, and flat early-return guards keep visible emitted tokens (`T5`) minimal for specialist models.

```ilo
tri n:n>n;s=*n +n 1;/s 2
test tri { ok tri 10 55 }
```

### 2. Fail-Closed Verified Action Space

An agent should never be able to talk its way around safety, types, contracts, or tests.

- **Blocking static verification (`--strict`):** Type errors, null-safety (`O T` requires explicit `??`/`?`/`!`), unhandled `R` errors (`ILO-W060` control-flow check), undeclared effect sigils (`ILO-W051` including `main` and higher-order callbacks), and unproved contracts (`ILO-W030`) fail closed with exit code `1`.
- **Interval + linear-inequality contract proving:** `req`/`ens` clauses are checked by a pure-Rust abstract interpreter tracking reassignments, branches, and calls, reporting per-obligation status (`proved` vs `runtime-checked`).
- **Zero-Docker capability sandbox (`--sandbox`):** Every side effect (`fs`, `net`, `http`, `env`, `io`, `run`, `spawn`) is denied by default. Canonicalized `--ro-dir` and `--rw-dir` flags block `..` traversal, symlink escapes, and HTTP redirect host switches. Deterministic `--max-steps` halts runaway loops (`ILO-R018`).
- **Tamper-evident external-key receipts (`--receipt`):** HMAC-SHA256 receipts bind source bytes, transitive `use` imports, canonical AST, test transcript, policy digest, verified engines (`--cross-engine`, `ILO-R703`), and runtime `stdout`/`#observe` hashes using a key strictly outside the project directory (`ILO-R701`).
- **Anti-reward-hacking gates:** `ilo test --distrust` runs AST mutation testing to flag vacuous tests and constant stubs. `ilo diff --base <rev>` reads `engineering/invariants.md` strictly from `<base>` and blocks weakened contracts (`ILO-D001`), deleted tests (`ILO-D002`), or `NON_OVERRIDABLE_CODES` bypasses (`ILO-D003`). `ILO-R701`, `ILO-R702`, `ILO-R703`, and `ILO-CAP-001` cannot be suppressed by any flag or pragma.

```ilo
safe-div a:n b:n>n req !=b 0
  /a b

checked-div a:n b:n>n
  =b 0 0
  safe-div a b

test checked-div { ok checked-div 10 2 5; ok checked-div 10 0 0 }
```

### 3. Self-Contained Units

Every function declares its parameters, return type, effect sigils (`/fs`, `/io`, `/http`, `/net`, `/time`, `/rand`), contracts (`req`/`ens`), and inline shadow `test` block. No mutable globals, no ambient authority.

```ilo
clamp-pct x:n>n
  <x 0 0
  >x 100 100
  x

test clamp-pct { ok clamp-pct -5 0; ok clamp-pct 42 42; ok clamp-pct 150 100 }
```

### 4. Weight-Native Vocabulary & Frozen Surface

`ilo` keeps a small, closed, frozen builtin vocabulary with zero unlexable aliases. A new builtin is added only when it replaces a hand-rolled workaround appearing across >= 3 independent runs and costing > 40 tokens. Rather than expecting untrained models to guess unfamiliar syntax from massive prompts, `ilo` ships open RLVR evaluation harnesses (`ilo rl-eval`) and compact local-runnable specialist LoRAs (`4B–8B` Q4_K_M GGUF) that emit valid `--strict` `.@` with zero spec prompt.

### 5. Graph-Reducible Context (`T2`)

Reading code scales with repository size; writing code does not. `ilo graph` and the MCP `ilo_graph_slice` tool extract only the target function body, referenced types, and transitive signature edges within a hard `max_tokens` budget — cutting `T2` context reads by an order of magnitude without losing call-graph visibility.

### 6. Structured Compiler-to-Agent Surface

Every compiler and runtime path emits deterministic, machine-readable JSON (`schemaVersion: 1`) or `sig-dsl` dual-render frames (`wire_human` + `SDSL` binary separating `active_facts`, `superseded`, `observations`, `ccr`, `fix_plan`, and `receipt_digest`). No screen-scraping, no prose ambiguity.

### 7. Execution Beats Context (Code Mode + Content-Addressed Blocks + Auto-CCR)

Do not stream 100,000 tokens of raw logs, JSON responses, CSV tables, or git diffs into an LLM when a `<10 ms` sandboxed script can reduce them to 40 tokens of verified facts.

- **`ilo_sandbox_run` (MCP):** Sub-10 ms zero-Docker execution with `--strict`, `--sandbox`, `--ro-dir`/`--rw-dir`, `#observe`, and external-key HMAC receipts.
- **Auto-CCR spill:** Any `stdout` exceeding `max_inline_tokens` (default `1,500`) spills verbatim to `~/.ilo/ccr/<sha256>.out` (`0600`) and returns a compact typed preview whose SHA-256 matches `receipt.stdout_sha256`.
- **Content-addressed reusable blocks (`.ilo-blocks/`):** Verified transforms hashed by canonical dense BLAKE3 and signed with external-key HMAC receipts, re-verified fail-closed before every run. Ships with 6 built-in starter blocks (`json-peek`, `jsonl-stats`, `csv-rollup`, `log-anomalies`, `test-summary`, `diff-stat`).

In the Phase 2C 10-task Code Mode benchmark (`Qwen4-35B-FP8`), verified Code Mode compressed `T3` tool outputs by **465.7×** (`608,723` → `1,307` tokens) at **8.84 ms** median MCP latency with **0/4** sandbox escapes, lifting downstream QA accuracy from **4/10 (40%)** on raw dumps to **10/10 (100%)** while cutting `T6` thinking tokens by **4.87×** (`2,885` → `592`).

## What ilo Is

A **minimal, fail-closed, verified execution surface** for agents: compact enough for specialist weights, strict enough to catch contract and capability bugs before execution, and fast enough to replace raw context dumps with `<10 ms` verified code.
