# The metric inverted, and the number never moved

*A token-efficiency benchmark for agent languages, and how ours changed meaning
without changing name.*

---

For a year this project carried one headline number: **ilo generates 62% fewer
tokens than Python.** It was the load-bearing claim — the whole reason a
token-optimised language is worth writing for an agent instead of letting the
agent write Python. It was measured, it was re-measured, and it survived several
rounds of hardening. It was also, on inspection, the *working-run* average: the
number you get after excluding repair loops, on the tasks ilo passed — which at
that point was 3 of 10. The failures burned 800–1000 tokens each in repairs, and
those costs sat outside the headline.

Then we added the arm it had been missing: a Python reference, run on the same
tasks, in the same process, interleaved in time.

The number inverted. ilo burned **4.21× (sonnet) / 4.37× (haiku)** *more* output
tokens than Python on first attempts, and 6.6× with repairs. Same harness, same
tasks, same models.

That inversion is not the interesting part. The interesting part is what we found
when we went to check *what those tokens were*.

## What the benchmark measures

Ten tasks, two models (haiku, sonnet), a frozen harness revision recorded in
every log line. Each cell is: give the model a task, run the program it wrote,
let it repair failures, count what it emitted.

The headline metric was `generation_tokens` — the running total of
`usage.output_tokens` reported by the provider on every attempt.

That name is the bug.

## 95% of it is not code

`generation_tokens` is `usage.output_tokens`, and the provider reports *thinking
tokens inside it*. So the harness was counting deliberation as if it were
program text.

Sampled cells, harness-recorded token count against the CLI transcript's own
`thinking_tokens` for that same call:

| cell | output_tokens | thinking_tokens | emitted code |
|---|---:|---:|---:|
| `simple-function`/haiku/ilo a1 | 4072 | **4040** | 38 chars |
| `with-dependencies`/haiku/ilo a1 | 3154 | **3114** | 58 chars |
| `pipeline-report`/sonnet/ilo a1 | 9215 | **8929** | 486 chars |
| `simple-function`/haiku/python a1 | 191 | 143 | 99 chars |

Across every assistant message in this bench's own session transcripts:
**2 588 579 of 2 721 577 output tokens are thinking — 95.1%** (haiku 96.7%,
sonnet 90.2%). A cell recorded as "12 072 tokens" is roughly 11.5k tokens of the
model deliberating and 600 tokens of program.

So a language that makes programs twice as dense moves that number by about one
percent. The metric was never measuring language density; it was measuring how
long the model thought.

## Why nobody caught it

Three compounding reasons, all of which are ordinary:

1. **The name didn't change when the meaning did.** `generation_tokens` still
   means "output tokens the provider billed". It stopped meaning "text the
   model emitted as code" when the served model started emitting thinking by
   default. A metric whose *name* is stable but whose *construct* silently
   shifts is worse than a broken metric, because every historical number stays
   comparable-looking.

2. **The model underneath moved.** The 2026-08-13 run recorded 28 output tokens
   for a 36-character program — essentially zero thinking. The same cell today
   records thousands. Between those runs the served model changed
   (`claude-sonnet-4-5` → `claude-sonnet-5`; haiku now emits thinking by
   default). **No token number on this board is comparable across that
   boundary**, and the harness had to be repaired to record the served model per
   cell so the column is provenance-backed at all.

3. **Both arms were affected equally — in the aggregate.** Thinking is
   deliberation about the *problem*, which both languages pay. So the ratio
   "should" cancel. It doesn't, because the share is model-dependent and
   difficulty-dependent. On a deliberately trivial one-line prompt the share
   falls to 97.8% (haiku) / 68.2% (sonnet) — N=1 probe each, and a *floor*, not
   the operating point, since the sweep's tasks are the ones that provoke
   deliberation. At haiku's ~98%, the emitted-code signal is a couple of percent
   of the metric; at sonnet's, it is a third.

## What survives, measured

The claim cannot be re-stated with the same number, so the harness was changed
to measure the thing the claim was always about: **emitted code volume** —
characters of the `code` each attempt produced. Same tasks, both arms
interleaved in one process:

| model | first attempt | all attempts |
|---|---|---|
| haiku | ilo 2127 vs py 3463 — **0.61×** | ilo 6661 vs py 3777 — 1.76× |
| sonnet | ilo 2204 vs py 2873 — **0.77×** | ilo 4057 vs py 3272 — 1.24× |

Historical run, same metric: sonnet first attempt **0.95×** (2563 vs 2705), all
attempts 3.11×.

That is a real, smaller, defensible claim:

- **ilo is 23–39% more compact than Python per first-attempt program.**
- **Retry overhead is what consumes the advantage.** Including repairs, ilo
  emits 1.76× (haiku) / 1.24× (sonnet) of Python's code volume, and on haiku
  that is driven almost entirely by two tasks (`grade-calculator`,
  `pipeline-report`) that needed two extra attempts each.

The efficiency constraint is **retries, not density**. Any further efficiency
work should target those failure modes before it targets compactness — a
conclusion the old metric could not have produced, because the old metric was
mostly counting the model thinking about them.

## Rules this bought us

- **Name the construct, not the counter.** `generation_tokens` was true and
  useless. `code_chars` and `thinking_tokens` are the constructs.
- **Decompose the measurement before trusting a ratio.** If a total mixes two
  quantities that move independently, a ratio over it is not a comparison.
- **Pin provenance.** Record which model actually served each cell — the
  requested alias is not the served model.
- **Treat a silent metric-meaning change as a data loss event.** Rows measured
  under the old construct are history, not a series. The trajectory table is
  kept in `JOURNEY.md`, explicitly not comparable.
- **Record the fix where the number is taken.** The harness now logs
  `usage.output_tokens_details.thinking_tokens` per attempt (revision
  `e1eac6a491536681`, superseding the `e32933036b0006ae` the §21 sweeps ran),
  so `code cost = output − thinking` is available directly, only when every
  attempt of a cell reported a split (unreported stays unknown, never folded
  into code), and the metric cannot silently change meaning again.

## Status, honestly

The N=3 A/B of the parser fixes has run on the repaired harness (JOURNEY §21).
Because token totals are deliberation-dominated, its conclusion rests on
**pass/fail flips**, not on token counts: 4 cells fixed, 1 regressed, 15
unchanged; haiku `pass@1` 0.54 → 0.62. A sign test over 4-vs-1 gives a one-sided
p of about 0.19 at N=3, so this A/B is **consistent with** the fix rather than
proof of it — the direct evidence remains the 13-case discriminator gate (base
9-fail → candidate 0-fail). Two tasks still fail on most attempts (both
parser-level: `pipeline-report`, `grade-calculator`). Two pre-existing VM defects
surfaced by the same corpus replay are filed as #794 and #795. Fourteen cells
were lost to a CLI `429` throttle and excluded from every rate rather than
scored.

The publishable claim today is narrower than the one this project used to make.
It is also the first version of it that we can defend.

---

*Reproduce:* `bench/closed-loop-bench.py`, `bench/JOURNEY.md` §20–§22,
`bench/ILO-VS-PYTHON.md`. All numbers above are recorded in `JOURNEY.md` with
their run identifiers.
