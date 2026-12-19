---
name: ilo-edit-loop
description: Use this when an ilo program fails and you need to recover or iterate. Covers the repair loop, JSON diagnostics, `--explain`, and fix patterns for the common ILO-XXXX classes.
---

# ilo edit loop

ilo verifies before it runs, every error carries a stable `ILO-XXXX` code, and diagnostics are one JSON object per line. Route on structure, not prose.

## Loop

1. `ilo check file.@ --json` - verify without running. Exit 0 means valid.
2. Exit 1: read the first diagnostic, route on `code`, edit at `span`. Re-check.
3. Bound retries at 3 per code. Same code three times: stop and dump.
4. Exit 0: `ilo run file.@`. `^e` on stdout is a runtime error; otherwise consume the value.

## Diagnostic shape

```json
{"code":"ILO-T004","message":"...","span":{"file":"x.@","line":3,"col":12,"len":5},"hint":"..."}
```

`code` prefix `L`/`P`/`T`/`R`. `span` 1-based. `hint` is usually the fix verbatim; apply it before guessing. Long form: `ilo explain ILO-XXXX`. Full code list: load `ilo-errors`.

## Common fixes

- **T006 arity** - signature is in the message; no named args.
- **T004 type mismatch** - body's last expression must match declared return.
- **T010 bare `!` rejected** - widen to `>R t e`, use `??`, or match.
- **P009 unparenthesised lambda** - wrap `(p:t>r;body)`.
- **T007 calling a value** - shadowed a builtin, or wrote `fn(x)` for `fn x`.
- **R012 capture not supported** - drop the capture or pass as arg (every public backend supports Phase 2 captures natively).
- **R030 HTTP** - `^e` is a domain outcome, not a panic.

## Escalation

Same `code` three times after applying `hint`: dump source + diagnostics, stop. `ILO-X###` is an internal code: file a bug.

## Tooling

`ilo check --strict --json` fails closed on warnings (`ILO-W030` `req`/`ens`, `ILO-W051` undeclared effect sigils, `ILO-W060` unhandled `R` Result). `ilo check --strict --sandbox --receipt receipt.json` signs a verification receipt with an external HMAC key (`~/.ilo/receipt.key` `0600` or `$ILO_RECEIPT_KEY`; in-project keys fail with `ILO-R701`); verify with `ilo receipt verify receipt.json`. `ilo run --strict --sandbox --allow-fs=/tmp --max-steps 50000 --json` enforces fail-closed capabilities, deterministic step caps (`ILO-R018`), and wraps stdout as `{"ok"|"error", "observations": [...]}` when `#observe` fires. `ilo test --doc <file.md>` executes fenced `ilo`/`@` markdown blocks. `ilo explain CODE --json` prints structured long-form help. `-j` is the short alias for `--json` everywhere.

## Anti-Shortcut Rules

Never weaken or remove `req`/`ens` contracts, never delete or trivialise shadow `test` blocks, never drop `--strict` to hide `ILO-W030`/`ILO-W051`/`ILO-W060`, and never store receipt keys inside the project directory (`ILO-R701`). Fix the code, not the gate.
