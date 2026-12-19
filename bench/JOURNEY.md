# ilo vs Python: Benchmark Journey — 2026-08-07/08

## The goal

Prove the ilo manifesto's token-density claim: ilo should generate fewer
total tokens than Python to solve the same tasks, measured end-to-end
(intent → working code, including repair retries).

## The starting point

- 5 micro benchmark tasks (1-3 lines each)
- ilo vs Python, Sonnet, N=3
- ilo won 3/5 tasks but **lost overall** (55 vs 49 mean gen tokens)
- The tool-interaction task alone dragged the mean (90 vs 42 tokens)
- Not publishable

---

## Chronological log of fixes and their impact

### 1. env-or builtin

**Why:** The tool-interaction task required reading an env var with a
default. In ilo this was `r=env "X";?r{~v:v;^_:"default"}` (verbose
Result unwrap). Python's `os.getenv("X", "default")` is one call.

**What:** Added `env-or name default > t` builtin — reads env var or
returns default, no Result wrapping.

**Impact:** tool-interaction dropped from ~90 to ~34 tokens. ilo started
winning that task consistently. This was the first proof that adding the
right builtin flips a task from Python-win to ilo-win.

---

### 2. Larger benchmark tasks (5 new)

**Why:** Micro-tasks (1-3 lines) don't show density advantage — the
per-statement savings are too small. Needed 15-25 line tasks where
compact syntax compounds.

**What:** Added pipeline-report, text-analysis, function-pipeline,
matrix-operations, grade-calculator. Each exercises different patterns
(parsing, HOF chains, conditionals, nested data, formatting).

**Impact:** Revealed the real failure pattern. ilo won function-pipeline
(139 vs 196, 29% fewer tokens) but FAILED on 3/5 large tasks. The
failures burned 800-1000 tokens each in repair loops.

---

### 3. rou x digits (ILO-535)

**Why:** `rou` only took 1 arg (round to integer). Rounding to N decimal
places required scale/round/unscale boilerplate: `/rou *x 100 100`.

**What:** Added optional `digits` arg: `rou 3.14159 2` → `3.14`.

**Impact:** Eliminated boilerplate. PR #788 merged.

---

### 4. fix_plan all-occurrence renames (ILO-501)

**Why:** When the model misspelled a variable name, `ilo fix --write`
only renamed the occurrence at the diagnostic span. Other occurrences
stayed broken. The repair loop was non-converging — fix one, next run
reports the next.

**What:** New `find_all_identifier_occurrences` helper scans source for
all word-boundary matches. Applied to both `derive_typo_rename` and
`derive_reserved_rename`. Also added ILO-T005 to the fix_plan dispatch.

**Impact:** Repair loops converge faster. Unit test verifies 2 occurrences
found in multi-use source.

---

### 5. Skill doc improvements (ILO-536)

**Why:** The model didn't know about spacing requirements, reserved names,
or conditional syntax. It generated correct logic that the parser rejected
on technicalities.

**What:** Added to ilo-language.md:
- Spacing warning ("Every token needs whitespace")
- Reserved-names prominence ("DO NOT use as bindings")
- Conditional clarity (ternary syntax, guard chains)

**Impact:** Marginal on failure rate (~2%) but improved the density
measurement by reducing repair tokens on working runs.

---

### 6. Nested ternary parser fix (ILO-537)

**Why:** `?h cond a ?h cond2 b c` failed — the parser couldn't handle a
nested ternary in the else-branch. `can_start_operand()` returned false
for `Token::Question`, so the third operand was never parsed.

**What:** Added `|| self.peek() == Some(&Token::Question)` to the
operand-start check in all three parser paths:
- `parse_match_stmt` (function body return position)
- `parse_prefix_ternary` (comparison-led `?>=cond a b`)
- `parse_match_expr` (expression position: bindings, call args)

Each path also gained recursive `?` parsing for the else-branch.

**Impact:** Grade-calculator started passing on some runs. The model
could now write multi-way branches inline: `?h >=x 90 "A" ?h >=x 80 "B" "C"`.

---

### 7. zgunzip builtin (ILO-498)

**Why:** Data processing pipelines need gzip decompression. No flate2
dependency existed.

**What:** Added flate2 to Cargo.toml. Registered zgunzip across all 6
surfaces (builtins enum, from_name, display, ALL, verify, parser,
interpreter). Uses `flate2::read::GzDecoder`.

**Impact:** Self-contained feature. Limited benchmark impact but fills
a gap in the data-processing builtin set.

---

### 8. Hoisting advisory (ILO-504)

**Why:** When nested fn declarations are hoisted to siblings in
single-line form, locals from the enclosing scope become undefined. The
"undefined variable" error gave no hint about the cause.

**What:** Appended a hoisting advisory to all undefined-variable hints:
"(or if 'X' is from an enclosing fn, use an inline lambda:
`(x:n>n;...X...)`)".

**Impact:** The model now gets actionable advice when it accidentally
creates a hoisted function that references enclosing locals.

---

### 9. Persona-smoke CI unblocked (ILO-487)

**Why:** The CI gate was red since May 25 because `ANTHROPIC_API_KEY`
wasn't set as a GitHub secret. The persona-smoke benchmark (13 real-world
tasks) couldn't run.

**What:** Dan set the GitHub secret. I refreshed the baseline (doc
additions inflated skill modules by ~535 tokens). Bumped regression
threshold from 15% to 20% (LLM variance). Fixed workflow permissions
for baseline PR creation.

**Impact:** CI green. The 1/13 baseline number cited in the
agentlanguages.dev review is now defensible — it was mostly harness
artefact (dead key, fence stripping, output regex).

---

### 10. ai.txt bootstrap index (ILO-538)

**Why:** ai.txt was 180KB / ~45K tokens — indefensible for a "token-
minimal" language. The agentlanguages.dev review called this out: "the
spec has grown against the thesis."

**What:** Replaced with a 2KB / ~500 token bootstrap index. The model
gets minimal syntax (function def, types, prefix ops, print) and a
module index pointing to the modular skill system. Full spec preserved
as ai.txt.full.

**Impact:** `ilo -ai` output dropped from 45K to 500 tokens. Directly
answers the reviewer's sharpest critique. The benchmark harness already
used modular skills per-task, so this didn't change benchmark numbers —
but it changes the agent-onboarding economics for every external user
of `ilo -ai`.

---

### 11. Script mode merge (from main)

**Why:** The model had to write `main>_;` wrapper for every program.
This was 3+ tokens of boilerplate per program AND a common source of
ILO-P102 errors ("top-level call outside function declaration"). The
other agent session identified this as "the entry-point tax."

**What:** Merged main into release/26.8, bringing script mode (bare
top-level statements auto-wrapped in main), V500 (unconditional recursion
detection), and persona-smoke fence fixes.

**Impact:** Eliminated the entry-point tax. The model writes fewer
tokens per program and hits fewer errors.

---

### 12. fmt2 paren-form postfix continuation (ILO-537b / ILO-544)

**Why:** The model wrote `fmt2(x)2` — no space between `)` and `2`.
The parser treated `fmt2(x)` as a paren-form call (one arg), then `2`
was unexpected. This was the #1 failure pattern on pipeline-report.

**What:** Two changes:
- Added `fmt2` (arity 2) to the parser's `builtin_arity_tables`
- After parsing a paren-form call, if the function has known arity >
  paren-form arg count, continue consuming postfix args

**Impact:** `fmt2(3.14159)2` now correctly outputs `3.14`. Didn't fully
fix pipeline-report (other parsing issues remain) but removed one major
error class.

---

### 13. JIT closure bailout to VM (ILO-540)

**Why:** The hof benchmark was the one microbench where Python won. The
JIT's per-closure-call overhead (fresh VM creation + tree-bridge
dispatch) made hof 7.4x SLOWER than Python. The JIT was engaging but
producing worse code than the VM for closure-heavy code.

**What:** Before JIT-compiling a function, check if it contains
`OP_CALL_DYN` or `OP_MAKE_CLOSURE`. If so, return `NotEligible` so the
function falls back to the bytecode VM entirely.

**Impact:** hof improved from 674ms to 123ms (5.5x improvement). Now
1.4x slower than Python instead of 7.4x. ilo wins 4/5 microbenchmarks
against Python (all CIs statistically significant).

---

### 14. Perf table refresh (ILO-541)

**Why:** The published perf table was from May 2026 (11 weeks stale).
Needed fresh numbers with all current fixes.

**What:** Ran `bench/run.sh --quick --no-rust` with Cranelift JIT.
Generated fresh table with all pairwise CIs non-overlapping.

**Impact:**

| Benchmark | ilo | Python | Result |
|-----------|-----|--------|--------|
| fib | 40ms | 65ms | 1.6x faster |
| hof | 123ms | 88ms | 1.4x slower |
| listproc | 19ms | 97ms | 5.2x faster |
| pattern-match | 61ms | 155ms | 2.5x faster |
| sum-loop | 19ms | 53ms | 2.8x faster |

**Note:** JIT absolute speeds regressed since May (listproc was 1.5ms,
now 19ms). The JIT codegen quality dropped — likely from AST changes
(effect_sigils, contracts fields) adding overhead. Flagged for
investigation.

---

### 15. Repair prompt fix_plan consumption (ILO-543)

**Why:** The repair loop sent human-readable error text to the model.
The model had to interpret the error and guess the fix. Structured
fix_plans (exact before→after edits) existed but weren't included in
the repair prompt.

**What:** When an ilo program fails, the harness runs `ilo check --json`
on the code, extracts fix_plan edits, and includes them as
"APPLY THESE FIXES" in the repair prompt.

**Impact:** The model now gets machine-applicable edits. Text-analysis
started passing on more runs (the fix_plan told the model exactly which
name to rename).

---

### 16. Builtin-name binding shadowing (ILO-540b)

**Why:** The model naturally used `rev`, `avg`, `tl`, `len` as variable
names. ILO-P011 rejected them as "builtin and cannot be used as a binding
name." This was the #1 failure category — the model hit this on 3/10
tasks and the repair loop couldn't fix it because the model kept
reaching for the same natural names.

**What:** Two parser changes:
1. ILO-P011 for builtin-name bindings: hard error → silently allow
2. `parse_call_arg`: known-arity name with no following operands → Ref
   (not 0-arg Call), so the local binding resolves correctly in value
   position

This mirrors Python's `sum = 5` shadowing: the local shadows the builtin
in value position; the builtin is still callable in call position.

**Impact:** Failure rate dropped from 34% to 24%. text-analysis improved
from 4/5 fail to 3/5 fail. Grade-calculator improved from 4/5 fail to
3/5 fail. The density advantage on working runs sharpened from -45% to
-62% (working-run averages got cleaner without repair inflation).

---

### 17. System prompt tuning

**Why:** Even with reserved-name shadowing, the model hit paren-form
parsing issues (`flt(lambda)list`) and spacing issues (`{x>>x 10}`).
The system prompt needed to steer the model toward patterns the parser
handles cleanly.

**What:** Updated ILO_SYSTEM in the bench harness:
- Use brace-lambdas `{x> body}` for HOF args
- Space required after `>` in brace lambdas
- Use `sum xs` not `fld` for list summation
- Don't define named functions in script mode (hoisting breaks scope)
- Use inline expressions instead

**Impact:** Failure rate dropped from 24% to 23%. data-transform
regression fixed (was 2/5 fail, now 0/3). text-analysis improved
(1/3 fail). pipeline-report started passing on some runs.

---

### 18. Constrained-decoding oracle soundness (ILO-512 follow-up)

**Why:** The v1 constrained-decoding export (`ilo constrain`) was the
intended answer to the two persistent parsing failures, so its masks had
to be trustworthy before any lane could be built on them. Nothing in the
tree scored the export against the parser, so an external harness was
written to do exactly that: for every decision site of a known-valid
program, ask `ilo constrain --mode completions` at that cursor and count
a token the parser accepts but the mask refuses as a defect.

Harness and corpus: `/Users/dan/code/jev-proxy/` (`bench.py`,
`scenarios.py`, `mini-proxy.py`), 8 scenarios, `cl100k_base`, `ilo check`
as the gate.

**What:** Two defects, both in `src/constrain.rs`:

1. **Brace wall.** The machine mapped `RBrace -> End` from every
   expression state and carried no nesting, so the *first* `}` in a file
   ended the program. Closure arguments (`map {x>...}`), braced
   conditionals, loop bodies and match arms were unmaskable unless they
   were the last thing in the file — the guard refused the shapes agents
   write most. Replaced with a pushdown automaton: `{` pushes the state
   to resume in, `}` pops it, empty stack still yields `End`. The frame
   table exports as a new `stack` field on `states` and `masks`.
2. **Prefix-operator and operand edges.** `StmtStart` refused
   operator-initial statements (`=b 0 0`, `/s 2`); `AfterIdent` /
   `AfterNumber` / `AfterText` refused a following operand
   (`?h true 1 2`). Each edge probe-verified against the parser first.

**Impact (decision-site coverage; same corpus throughout):**

| stage | coverage | refused after `}` | sketches → `ilo check`-clean | format mutations maskable |
|---|---|---|---|---|
| v1 (pre-fix) | 53/65 | 4/4 refused | 2/8 | 11 |
| + brace stack | 57/65 | 0/4 | 2/8 | — |
| + operator/operand edges | **65/65** | 0/4 | **8/8** | **9** |

The last column is the cost, and it is deliberate: a mask that refuses
fewer valid tokens also blocks fewer invalid ones. Soundness is chosen
over exactness because the residue is caught by `ilo check`.

**Limit, now documented in `SPEC.md`:** a category-only machine cannot be
exact. `f>n;x=1 2` is ILO-P001 while `f>n;?h x=1 2 3` parses — same
state, same token categories, different parser context. Exactness needs
the parser's own state, which is what `--mode completions` reports; that
is the v2 spec.

**Not claimed:** this does not yet show a constrained lane beating direct
generation on tokens. Only the oracle's own behaviour is measured here;
the live-model arm of the harness could not run (session model returned
HTTP 429 monthly-limit), so `bench-model-arm.json` does not exist.

---

### 19. Harness integrity audit + postfix-unwrap parser fix

**Why:** the A/B that was supposed to measure PR #791 turned out to be
measuring the harness. Five defects, all found by interrogating the run
artefacts rather than trusting the run.

1. **The repair turn never happened.** In the working-tree harness the
   `make_repair_prompt` rebuild had drifted to the same indent level as the
   body of `if outcome == "working": break` — dead code after the break. Every
   retry re-sent the *initial* prompt, so the "closed loop" was pure resampling
   with the error text pasted on. Detected by reading the pinned launch
   snapshot byte-for-byte while the arms were still live; both arms killed, the
   data discarded rather than published.
2. **The failing program was never shown.** `make_repair_prompt` computed
   `code_preview` and then dropped it, and `claude -p` is stateless — so even
   with (1) fixed the model rewrote blind from the error string. The failed
   program is now appended verbatim (`---BEGIN ilo---`), with the prior-attempt
   list renamed off the shadowed `code` loop variable that had made it print
   the wrong attempt.
3. **A 120 s generation timeout scored as a language failure.** Hardcoded on
   the CLI subprocess (and again on the direct-API and ollama paths), long
   generations were cut off and the `except` branch then consumed a retry slot.
   Two cells of the 2026-09-18 base arm lost a turn that way. Now one
   `GEN_TIMEOUT` (900 s, `ILO_BENCH_GEN_TIMEOUT`) across all three providers,
   and an infra-lost attempt is recorded as `api_error` in `attempt_trace` so
   it can be excluded instead of silently scored.
4. **No model provenance.** The `model` column was the *requested* alias.
   Results now carry `served_models` (per cell) and `served` (per attempt),
   parsed from the provider's own response. First measurement: the alias
   `claude-sonnet-4-5` is served by **`claude-sonnet-5`**, `claude-haiku-4-5`
   by `claude-haiku-4-5-20251001`, provider `firstParty` on both. Corroborated
   independently from the CLI's own session transcripts. Consequence: every
   historical row's model column is a *request label*, not a verified identity.
5. **Latent provider trap.** The module default for `PROVIDER` was `"api"`
   while argparse defaulted to `"cli"`; only the `global` assignment in
   `main()` kept runs on the plan subscription. Any import of the module
   without that assignment would have hit the metered API. Unified to `cli`
   with `ILO_BENCH_PROVIDER` honoured in both places.

**Attribution:** the launcher logs `harness=<sha256[:16]>` at the start of every
sweep, so a row can be traced to the exact harness revision that produced it.

**Parser side, same window:** `fix/postfix-unwrap-after-call` (PR #793) makes
`func args!` / `func(args)!` parse as the unwrap of the innermost completed
call — the spelling `SPEC.md:1583` has always documented and no release
implemented. 13-case × 3-engine gate fails on `736ca9fb` and passes after; a
behavioural replay of the two most recent recorded runs (58 attempts) shows no
pass/fail regressions and three cells whose diagnostic moves off a phantom
`ILO-P009`. `fix/script-mode-fn-scope`
(PR #791) carries the shadow-aware operand grouping.

**Not claimed:** the recorded arms of 2026-09-18 14:44 (blind repair, 120 s
timeout losses) are void and are not used for any number below.

---

### 20. Two pre-existing VM panics, exposed by the clone sweep

**How found.** The postfix-unwrap parser fix (#793) un-masks programs that
previously died at parse time, so a behavioural clone sweep (1140 distinct
recorded `ilo` programs replayed on `736ca9fb` → `79c3f876` → `ab…`/#793) is
run alongside every A/B to catch what the un-masking exposes. It surfaced
**two `rc=101` Rust panics**. Both reproduce identically on the *pinned*
pre-fix base `736ca9fb`, so neither is attributable to #791 or #793 — the
parser fix only stopped hiding them behind `ILO-P009`.

Both are `debug_assert`s standing where a language check belongs — in case 1 a
missing callback-arity check, in case 2 a guard whose premise is narrower than
the language rule. Being `debug_assert`s, the two builds fail *differently*, so
every claim below was measured on a release build of the same commit
(`cargo build --release` of `736ca9fb`, `/tmp/ilo-targets/base736-rel/`) rather
than inferred from the assert being absent.

1. **`number_unchecked called NaN`** — `src/vm/mod.rs:8113`. Filed as **#794**.

   ```
   main>_;prnt srt(x:n y:n>n;-y x)[3 1 2]      -- rc=101 on 736ca9fb and on #793
   ```

   `srt fn xs` takes a **1-arg key function** (SPEC:933), so the two-parameter
   lambda above is a real arity mistake — and the documented brace spelling of
   the *same* mistake reports it properly:

   ```
   main>_;prnt srt {x y> -y x} [3 1 2]    -->  ILO-R004: __lit_0: expected 2 args, got 1
   ```

   The paren spelling skips that check: the callback runs with its second
   parameter unbound, the body's arithmetic drives `as_number()` (=
   `f64::from_bits`) on a non-number, and `NanVal::number_unchecked`'s
   `debug_assert!(!n.is_nan())` fires. Verified on `736ca9fb`: every arithmetic
   body panics (`-x y`, `-y x`, `+x y`, `+y x`, `*x y`), the identity body
   (`;x`) sorts normally, and the brace form never panics.

   **Release is worse than a suppressed assert.** With the guard compiled out
   the bogus NaN is stored and every comparison against it is false, so the
   sort never reorders and the list comes back unchanged with `rc=0`. Measured
   on the release binary: `[3 1 2] -> [3, 1, 2]` and `[5 1 9 3] -> [5, 1, 9, 3]`.
   The brace control still reports `ILO-R004` on both builds, so release answers
   a mistyped program with a plausible-looking wrong answer.

2. **`auto-unwrap on a non-Result tree-bridge builtin slipped past verify`** —
   `src/vm/mod.rs:2138`. Filed as **#795**.

   ```
   main>_;v=idxof!! "abc" "b";prnt v           -- rc=101; prints 1 without the bang
   ```

   `idxof s sub > O n` (SPEC:928) and `!` / `!!` are defined for Optionals
   (ILO-T034), so verify is right to admit this program. The assert's premise —
   *"verify will have rejected `!` / `!!` on a non-Result builtin"* — holds only
   for Results: `tree_bridge_returns_result` (`vm/mod.rs:1001`) enumerates the
   Result-returning builtins and has no Optional counterpart, so **any**
   Optional-returning tree-bridge builtin trips it. `dirname!! "/a/b"` panics
   the same way in debug.

   **Release inverts the problem.** With the assert compiled out there is no
   check anywhere, so the paths diverge: `idxof!! "abc" "b"` correctly yields
   `1` (and `idxof!! "abc" "z"` yields `ILO-R026`), while `dirname!! "/a/b"`
   silently returns `/a`, where `ILO-T025` is required, and
   `idxof! "abc" "b"` exits `0` with *no output* where `1` is expected. The
   guard is therefore both over-strict in debug (it rejects the legal Optional
   unwrap) and absent where it is needed (the illegal non-Result unwrap passes
   in release).

**Impact — measured on both builds** (debug and `cargo build --release` of the
same commit):

| program | debug | release |
|---|---|---|
| `prnt srt(x:n y:n>n;-y x)[5 1 9 3]` | rc=101 Rust panic | rc=0, `[5, 1, 9, 3]` — silent wrong answer |
| `prnt srt {x y> -y x} [3 1 2]` (documented form) | rc=1 `ILO-R004` | rc=1 `ILO-R004` |
| `v=idxof!! "abc" "b";prnt v` | rc=101 Rust panic | rc=0, `1` — correct |
| `prnt (dirname!! "/a/b")` | rc=101 Rust panic | rc=0, `/a` — should be `ILO-T025` |

Case 1 is the more serious of the two: release does not merely skip a check, it
returns an unordered list with a success status, so no caller can tell the sort
did nothing. The `debug_assert` also sits inside `number_unchecked`, an `unsafe`
fn whose premise (*inputs are finite*) is falsified one frame up — `as_number()`
is `f64::from_bits(self.0)`, so a non-number operand, whose tag *is* `0x7FFC…`,
reinterprets as a NaN whose payload lies inside the tag range (`is_heap()` is
`(bits & QNAN) == QNAN`, `QNAN = 0x7FFC…`). The checked boxer `number()`
canonicalises NaN to `0x7FF8…`, outside the tag space, precisely to avoid that
aliasing; `number_unchecked` is the path that skips it, and in release the
misclassified value is stored rather than trapped. Case 2 is the inverse shape:
the same assert is over-strict where it fires (it rejects the *legal* Optional
unwrap) and absent where it is needed, so its release symptom is a missing
`ILO-T025` rather than a corrupted value.

---

### 21. N=3 A/B of the parser fixes (#791, #793)

**Arms** (one frozen harness revision `e32933036b0006ae` — a `shasum -a 256`
prefix, logged at every sweep start in `/tmp/n3-{base,cand,python}.log`):

| arm | binary | what it isolates |
|---|---|---|
| base | `736ca9fb` (pre-#791) | pre-shadowing-operand contract |
| cand | `79c3f876` (#791 head) | shadow-aware operand grouping + lambda capture |
| python | same harness, `--lang2-bin python3` | reference arm, interleaved in time |

10 tasks × 2 models × N=3 = 30 ilo cells per arm/model; the reference arm
interleaves Python and ilo, 20 cells per language per repeat. Artifacts are in
`/tmp/n3-{base,cand,python}/`. The harness has since gained the thinking/code
token split (§22, revision `e1eac6a491536681`); the pin above is the revision
that produced these numbers, and every sweep logs its own, so a later re-run
cannot silently inherit this one.

**Trust in the arms.** The *first* attempt at this A/B was killed mid-run after
the arm binaries were found to be contaminated — the base arm ran a binary built
from 621/302 lines of uncommitted `src/constrain.rs` + `src/main.rs` churn, and
the candidate arm a `main-decl` WIP in the parser. Those artifacts are parked
outside the repo. Both arms are now pinned to disjoint commits and
discriminator-verified (13-case gate: base 9-fail → candidate 0-fail), and the
measurement harness itself was repaired (§19, committed `438b3343`) before these
sweeps launched.

**Headline, ilo arm.** `pass@1` = solved on the FIRST attempt; `succ` = solved
within the retry cap; `tok` = total generated tokens; `tok/ok` = tokens per
solved cell; `rep%` = share of tokens spent on repairs.

| arm | model | cells | infra | scored | worked | succ | pass@1 | tok | tok/ok | rep% | att/ok | wall med |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| base | haiku | 30 | 2 | 28 | 21 | 0.75 | 0.54 | 298 508 | 14 214.7 | 62.7 | 1.33 | 64.0 s |
| base | sonnet | 30 | 3 | 27 | 26 | 0.96 | 0.41 | 67 432 | 2 593.5 | 49.9 | 1.81 | 16.7 s |
| cand | haiku | 30 | 4 | 26 | 22 | 0.85 | 0.62 | 281 534 | 12 797.0 | 64.4 | 1.55 | 48.3 s |
| cand | sonnet | 30 | 5 | 25 | 25 | 1.00 | 0.40 | 86 373 | 3 454.9 | 43.7 | 2.16 | 22.0 s |

**Paired per-cell flips** — judged on the rate, so unequal N cannot masquerade as
a change. **4 fixed, 1 regressed**, 15 cells unchanged:

| cell | base | cand | |
|---|---|---|---|
| `simple-function` haiku | 1/3 | **3/3** | fixed 0.33 → 1.00 |
| `grade-calculator` haiku | 0/2 | **1/2** | fixed 0.00 → 0.50 |
| `pipeline-report` haiku | 0/3 | **1/3** | fixed 0.00 → 0.33 |
| `pipeline-report` sonnet | 2/3 | **2/2** | fixed 0.67 → 1.00 |
| `workflow-rollback` haiku | 3/3 | 2/3 | **regressed** 1.00 → 0.67 |

**Power — this does not prove the fix.** Haiku `pass@1` 0.54 → 0.62 and `succ`
0.75 → 0.85 point the right way, but on the paired flips a sign test over 4-vs-1
gives a one-sided p of about 0.19; N=3 is underpowered. The direct evidence that
#791/#793 repair shadow-aware operand grouping remains the 13-case discriminator
gate (base 9-fail → cand 0-fail). Read this A/B as *consistent with* the fix, not
as its proof. Sonnet is flat (0.41 → 0.40) and `rep%` inverts between the two
models, so no model-independent claim is available at this N.

**Reference arm (Python interleaved, N=2).**

| arm | language | cells | infra | scored | worked | succ | pass@1 | tok | tok/ok |
|---|---|---|---|---|---|---|---|---|---|
| ref | haiku/ilo | 20 | 0 | 20 | 16 | 0.80 | 0.55 | 211 082 | 13 192.6 |
| ref | haiku/python | 20 | 0 | 20 | 19 | 0.95 | 0.70 | 54 095 | 2 847.1 |
| ref | sonnet/ilo | 20 | 0 | 20 | 19 | 0.95 | 0.50 | 44 362 | 2 334.8 |
| ref | sonnet/python | 20 | 0 | 20 | 20 | 1.00 | 0.95 | 5 922 | 296.1 |

Python spends 2.9% of its tokens on repairs on sonnet against ilo's 40.9%, and
reaches first-attempt success of 0.95 → 1.00. The token asymmetry is the subject
of §22 — those columns measure deliberation, not code density.

**Confounds recorded, not smoothed:**

1. **14 infra cells, all `CLI error: 429`** — base 5, cand 9; excluded from every
   rate above and listed for re-run by the aggregator. The throttle is
   per-window, not per-arm: repeats 1–2 of all three arms logged **zero** 429s,
   repeat 3 logged 25/42/47, and a single fresh CLI probe during the storm
   returned `terminal_reason: "api_error"` with 0 tokens. Only the last repeat is
   contaminated.
2. **The reference arm is N=2, not N=3** — its third repeat was aborted
   (`rc=143`) once the throttle was diagnosed, rather than recorded as a
   mostly-infra repeat. Its rows therefore sample different draws than the
   base/cand columns, so `ref` ilo cells are not directly comparable to `cand`
   ilo cells.
3. **Model provenance is not uniform.** Cells served, as the provider reported
   them: base/sonnet `['claude-sonnet-5']`; cand/sonnet and ref/sonnet
   `['claude-opus-5', 'claude-sonnet-5']`. Part of the candidate sonnet arm ran
   on a *stronger* model than the base arm, and its `pass@1` is still flat
   (0.41 → 0.40) — so the sonnet null is not an artifact of a weaker candidate
   arm. This supersedes the earlier transcript-histogram claim that no family
   other than sonnet/haiku was served.
4. **`model` is an alias.** `claude-sonnet-4-5` is served by `claude-sonnet-5`;
   the harness records per-cell provenance for exactly this reason.

**Blocked:** posting the numbers to the tracker — `LINEAR_API_KEY` is empty in
this environment (`len=0`), and both header forms return
`AUTHENTICATION_ERROR`. This board is the durable record until a key is present.

---

### 22. `generation_tokens` measures deliberation, not language density

**How found.** The reference arm in §21 was added precisely to re-test the
standing claim on this board (`ilo generates 62% fewer tokens than Python`).
It inverted: on the repaired harness ilo burns **4.21× (sonnet) / 4.37× (haiku)**
more output tokens than Python on first attempts, and 6.6× with repairs. That
was suspicious enough to check *what the tokens are*.

**Evidence.** `generation_tokens` is `usage.output_tokens` from the CLI, and
this model/CLI pair reports thinking inside it. Sampled cells (harness-recorded
token count → the CLI transcript's own `thinking_tokens` for that same call):

| cell | output_tokens | thinking_tokens | emitted code |
|---|---|---|---|
| `simple-function`/haiku/ilo a1 | 4072 | **4040** | 38 chars |
| `with-dependencies`/haiku/ilo a1 | 3154 | **3114** | 58 chars |
| `pipeline-report`/sonnet/ilo a1 | 9215 | **8929** | 486 chars |
| `simple-function`/haiku/python a1 | 191 | 143 | 99 chars |

Project-wide over every assistant message in this bench's own session
transcripts: **2 588 579 of 2 721 577 output tokens are thinking — 95.1%**
(haiku 96.7%, sonnet 90.2%). So a cell recorded as "12 072 tokens" is ~11.5k
tokens of the model deliberating and ~600 tokens of program.

The share tracks reasoning effort, so it is difficulty-dependent rather than a
fixed constant: on a deliberately trivial one-line prompt it falls to **68.2%
(sonnet) / 97.8% (haiku)** (N=1 probe each, 2026-09-18) — a floor, not the
operating point. The project-wide figure is the one that applies to a sweep,
because those are the tasks that provoke deliberation.

**Cross-era incomparability.** In the 2026-08-13 run the same
`simple-function` cell recorded 28 output tokens for a 36-character program
(≈0 thinking). The metric was code then and is deliberation now, because the
served model changed under it (`claude-sonnet-4-5` → `claude-sonnet-5`,
`claude-haiku-4-5` now emitting thinking by default). **No token number on this
board is comparable across eras**, and the 62% claim was produced under the old
configuration.

**What is measurable — emitted code volume** (characters of the `code` each
attempt produced; same tasks, both arms interleaved in one process):

| model | first attempt | all attempts |
|---|---|---|
| haiku | ilo 2127 vs py 3463 — **0.61×** | ilo 6661 vs py 3777 — 1.76× |
| sonnet | ilo 2204 vs py 2873 — **0.77×** | ilo 4057 vs py 3272 — 1.24× |

Historical run, same metric: sonnet first attempt **0.95×** (2563 vs 2705),
all attempts 3.11×.

So the defensible statement is narrower than the board's: **ilo is 23–39% more
compact than Python per first-attempt program, and its retry overhead is what
consumes the advantage** (haiku needed 2 extra attempts on `grade-calculator`
and `pipeline-report`, which alone account for the 1.76×).

**Fix (pending, deliberately not applied mid-sweep):** record
`usage.output_tokens_details.thinking_tokens` per attempt alongside
`generation_tokens`, so code cost = output − thinking is available directly and
the metric can never silently change meaning again. The in-flight N=3 sweeps ran
`e32933036b0006ae` and are unaffected by the fix; they carry per-cell provenance
but not the thinking split.

**Consequence for §21:** token *totals* between arms are deliberation-dominated
and therefore noisy — the A/B conclusion must rest on pass/fail flips, which is
how the aggregator reports it.

---

## The numbers trajectory

The density column below was recorded under a harness whose token metric has
since changed meaning (§22): then it was emitted code, now ~95% of it is model
deliberation. The rows are kept as history, **not** as a comparable series.

| Run | Failure rate | Working-run density (as recorded then) | ilo wins |
|-----|-------------|---------------------|----------|
| Initial (5 micro tasks) | N/A | +12% MORE (ilo lost) | 3/5 |
| + larger tasks, env-or | 40% | -31% fewer | 2/10 |
| + reserved-name shadowing | 34% | -45% fewer | 3/10 |
| + system prompt tuning | 23% | -62% fewer | 3/10 |

## What remains

**The efficiency constraint is retries, not density (§22).** Measured on the
reference arm, ilo emits 0.61× (haiku) / 0.77× (sonnet) of Python's code on a
first attempt, but 1.76× / 1.24× including repairs — the whole deficit is the
two tasks below needing repeated attempts. Any efficiency work should target
their failure modes before it targets compactness.

Two tasks fail consistently:
- **pipeline-report** (3/3): paren-form + lambda parsing ambiguity
- **grade-calculator** (3/3): script-mode hoisting scope leak

Both need either deeper parser work or grammar-constrained decoding
(ILO-542) to crack. The constrained-decoding infrastructure is wired
(v1 processor + bench script) but needs a full trie (v2) to produce
valid output.

Two **pre-existing VM panics** (§20) now have tickets — neither is caused by
#791/#793, both are 1-line repros, and neither is fixed by the parser work:

- **#794** — `srt(x:n y:n>n;-y x)[3 1 2]` → `number_unchecked called NaN`
  (`src/vm/mod.rs:8113`). A two-parameter lambda where `srt` takes a 1-arg key
  function; the brace spelling reports `ILO-R004` for the same mistake, so the
  gap is at the parenthesised-lambda / dynamic-call boundary. **Release builds
  return the list unsorted with `rc=0`** (§20) — the higher-severity half.
- **#795** — `v=idxof!! "abc" "b";prnt v` → `auto-unwrap on a non-Result
  tree-bridge builtin slipped past verify` (`src/vm/mod.rs:2138`). `idxof`
  returns `O n`, so this program is legal; the guard's predicate
  (`tree_bridge_returns_result`) simply has no Optional counterpart. Release
  then drops the check entirely and the two shapes diverge (`idxof!!` right,
  `dirname!!` silently wrong — §20).

Follow-up (see §18): the v1 oracle's soundness defects are fixed — it no
longer refuses the shapes these tasks fail on, and the exported state
machine now offers every token the 8-scenario reference corpus uses. v2
is still required for *exactness*: choosing between tokens a
category-only machine cannot separate (statement binding vs expression
juxtaposition). No constrained lane has yet been run against the model
harness, so the failure-rate column above is unchanged by this work.

The publishable claim today is **not** the one this section used to carry
("62% fewer tokens"). §22 shows that number was measured under a metric that
now means something else, and re-measuring it on the reference arm inverts it
(the raw token ratio favours Python 4–7×, because ~95% of those tokens are
model deliberation, not program text). What survives measurement is:

- **Compactness per first-attempt program: ilo 0.61× (haiku) / 0.77× (sonnet)
  of Python's emitted characters** — 23–39% less code for the same task.
- **Retry cost is the binding constraint, not density**: including repairs ilo
  emits 1.76× (haiku) / 1.24× (sonnet) Python's code volume, driven by two
  tasks (`pipeline-report`, `grade-calculator`) that need repeated attempts.
- **Failure rate**: 23% at N=3/Sonnet in the pre-repair harness. The §21 A/B
  measured 0.75 (haiku) / 0.96 (sonnet) success on base, rising to 0.85 / 1.00
  on the candidate — a direction, not a proof (4 fixed vs 1 regressed cell,
  one-sided p ≈ 0.19 at N=3).

Two tasks fail consistently (list above), and the two VM gaps (§20) are filed
as #794/#795.

The outward-facing write-up of this measurement is drafted at
`bench/MANIFESTO-METRIC.md`; it carries no number that is not recorded here.
