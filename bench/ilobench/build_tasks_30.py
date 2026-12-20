#!/usr/bin/env python3
"""Generate the frozen 30-task 6-term `iloBench` suite (10 algo + 10 ETL + 10 Code Mode)
and run an automated anti-leakage audit against all `ilo-finetune` training corpora.
"""

from __future__ import annotations

import json
import re
from pathlib import Path

OUT_DIR = Path(__file__).resolve().parent
OUT_JSON = OUT_DIR / "tasks_30.json"

TASKS = [
    # ── Category A: 10 Pure Algorithms & Transforms ──────────────────────────
    {
        "id": "algo-01-josephus-survivor",
        "category": "algo",
        "description": (
            "Solve the Josephus elimination circle for n = 17 people numbered 1..17 "
            "counting out every k = 3rd person until one remains. Print ONLY the 1-indexed survivor number."
        ),
        "expected_output": "11",
    },
    {
        "id": "algo-02-run-length-encode",
        "category": "algo",
        "description": (
            'Run-length encode the string "aaabbcdddda" as "<count><char>" concatenated '
            'with no spaces (example: "aab" -> "2a1b"). Print ONLY the encoded string.'
        ),
        "expected_output": "3a2b1c4d1a",
    },
    {
        "id": "algo-03-prime-sum",
        "category": "algo",
        "description": (
            "Compute the sum of all prime numbers less than or equal to 50. "
            "Print ONLY the integer sum."
        ),
        "expected_output": "328",
    },
    {
        "id": "algo-04-moving-window-avg",
        "category": "algo",
        "description": (
            "Given the numbers [10, 20, 30, 40, 50, 60], compute the 3-element simple moving "
            "average for every contiguous window of length 3, formatted to 2 decimal places "
            "and joined by commas. Print ONLY the resulting string."
        ),
        "expected_output": "20.00,30.00,40.00,50.00",
    },
    {
        "id": "algo-05-ascending-runs",
        "category": "algo",
        "description": (
            "In the sequence [4, 7, 9, 2, 5, 1, 1, 3, 6, 8, 2], count how many maximal "
            "strictly increasing contiguous runs have length >= 2, and find the maximum run length. "
            "Print ONLY `runs=<R> max=<M>`."
        ),
        "expected_output": "runs=3 max=4",
    },
    {
        "id": "algo-06-digit-root-batch",
        "category": "algo",
        "description": (
            "Compute the digital root (repeatedly sum decimal digits until a single digit remains) "
            "for each number in [9875, 12345, 999, 7]. Print the 4 single digits joined by commas."
        ),
        "expected_output": "2,6,9,7",
    },
    {
        "id": "algo-07-gcd-lcm-pair",
        "category": "algo",
        "description": (
            "Compute gcd(84, 36) and lcm(12, 15). Print them as `<gcd>,<lcm>` with no spaces."
        ),
        "expected_output": "12,60",
    },
    {
        "id": "algo-08-matrix-diag-sum",
        "category": "algo",
        "description": (
            "Given the 3x3 matrix [[2, 4, 6], [1, 5, 9], [3, 7, 8]], compute the main diagonal "
            "sum (top-left to bottom-right) and anti-diagonal sum (top-right to bottom-left). "
            "Print them as `<main>,<anti>`."
        ),
        "expected_output": "15,14",
    },
    {
        "id": "algo-09-second-largest",
        "category": "algo",
        "description": (
            "Find the second-largest DISTINCT integer in [14, 9, 27, 27, 3, 18, 18, 27]. "
            "Print ONLY that integer."
        ),
        "expected_output": "18",
    },
    {
        "id": "algo-10-histogram-buckets",
        "category": "algo",
        "description": (
            "Bucket the values [5, 12, 19, 24, 31, 39, 45, 50] into low (< 20), "
            "mid (20..39 inclusive), and high (>= 40). Print ONLY `low=<L> mid=<M> high=<H>`."
        ),
        "expected_output": "low=3 mid=3 high=2",
    },

    # ── Category B: 10 Messy Text / CSV / JSON ETL & Normalisation ───────────
    {
        "id": "etl-01-ini-clean",
        "category": "etl",
        "description": (
            "Parse this messy INI config (skip blank lines and `#` comment lines, trim keys and values, "
            "lowercase keys, last duplicate key wins):\n"
            "  # app settings\n"
            "  Host = db.internal \n"
            "  \n"
            "  PORT=5432\n"
            "  host = db2.internal\n"
            "  Mode = read-only\n"
            "Sort keys alphabetically and print each as `key=value` on its own line."
        ),
        "expected_output": "host=db2.internal\nmode=read-only\nport=5432",
    },
    {
        "id": "etl-02-csv-filter-sum",
        "category": "etl",
        "description": (
            "Parse these CSV rows (`sku,qty,price`), skip the header and any row with non-numeric "
            "qty or price, keep only rows where qty >= 2, and sum `qty * price`:\n"
            "sku,qty,price\n"
            "A1,3,4.50\n"
            "B2,1,99.00\n"
            "C3,bad,5.00\n"
            "D4,4,2.25\n"
            "E5,2,10.00\n"
            "Print ONLY the total formatted to 2 decimal places."
        ),
        "expected_output": "42.50",
    },
    {
        "id": "etl-03-jsonl-status-tally",
        "category": "etl",
        "description": (
            "Parse these 5 JSONL lines (skip malformed JSON lines, count valid and bad lines, "
            'and count occurrences of the "status" field sorted alphabetically):\n'
            '{"id":1,"status":"ok"}\n'
            '{"id":2,"status":"retry"}\n'
            '{broken json\n'
            '{"id":3,"status":"ok"}\n'
            '{"id":4,"status":"fail"}\n'
            "Print ONLY `valid=<V> bad=<B> fail=<F> ok=<O> retry=<R>`."
        ),
        "expected_output": "valid=4 bad=1 fail=1 ok=2 retry=1",
    },
    {
        "id": "etl-04-tag-dedupe-canonical",
        "category": "etl",
        "description": (
            'Normalise the messy tag string "  Rust , AI, rust ,  ML , ai , , Go " by splitting on '
            "commas, trimming whitespace, lowercasing, dropping empty items, deduplicating, and "
            "sorting alphabetically. Print ONLY the comma-joined result."
        ),
        "expected_output": "ai,go,ml,rust",
    },
    {
        "id": "etl-05-kv-default-fill",
        "category": "etl",
        "description": (
            "Normalise these 3 pipe-separated records. Each record has `id`, optional `tier` "
            '(default "free"), and optional `region` (default "eu"). Trim spaces around keys/values:\n'
            "id=u1 | tier=pro | region=us\n"
            "id=u2 | region=ap\n"
            "id=u3 | tier=team\n"
            "Print 3 lines formatted as `<id>:<tier>:<region>` in input order."
        ),
        "expected_output": "u1:pro:us\nu2:free:ap\nu3:team:eu",
    },
    {
        "id": "etl-06-semver-major-count",
        "category": "etl",
        "description": (
            'Given version strings ["v1.2.0", "v2.0.1", "v1.9.3", "invalid", "v2.4.0", "v3.0.0"], '
            "count how many start with `v2.` and how many start with `v1.`. "
            "Print ONLY `v1=<A> v2=<B>`."
        ),
        "expected_output": "v1=2 v2=2",
    },
    {
        "id": "etl-07-host-counts",
        "category": "etl",
        "description": (
            "Extract the hostname (strip `http://` or `https://`, strip path `/...`, strip `:port`) "
            "from these 5 URLs and count occurrences sorted alphabetically by host:\n"
            "https://api.acme.io/v1/users\n"
            "http://cdn.acme.io:8080/img.png\n"
            "https://api.acme.io:443/v2/health\n"
            "https://auth.acme.io/login\n"
            "https://cdn.acme.io/app.js\n"
            "Print ONLY `api.acme.io=<N>,auth.acme.io=<N>,cdn.acme.io=<N>`."
        ),
        "expected_output": "api.acme.io=2,auth.acme.io=1,cdn.acme.io=2",
    },
    {
        "id": "etl-08-latency-summary",
        "category": "etl",
        "description": (
            "Parse these telemetry lines, keep ONLY rows where `svc=auth`, and compute count, "
            "min, max, and average `ms` (average to 2 decimal places):\n"
            "svc=auth ms=20\n"
            "svc=pay ms=90\n"
            "svc=auth ms=50\n"
            "svc=auth ms=35\n"
            "svc=pay ms=12\n"
            "Print ONLY `count=<C> min=<MN> max=<MX> avg=<AVG>`."
        ),
        "expected_output": "count=3 min=20 max=50 avg=35.00",
    },
    {
        "id": "etl-09-colon-ledger-rollup",
        "category": "etl",
        "description": (
            "Group these colon-separated ledger entries (`dept:amount`), skipping entries with "
            "non-numeric amounts, and sum per department sorted alphabetically (2 decimal places):\n"
            "ops:12.50\n"
            "ml:40\n"
            "ops:7.50\n"
            "sec:invalid\n"
            "ml:10.25\n"
            "Print ONLY `ml=<M>,ops=<O>`."
        ),
        "expected_output": "ml=50.25,ops=20.00",
    },
    {
        "id": "etl-10-template-expand",
        "category": "etl",
        "description": (
            'Expand placeholders in template "https://[HOST]:[PORT]/api/[VER]" by replacing '
            '"[HOST]" -> "spark1.local", "[PORT]" -> "8888", "[VER]" -> "v1". '
            "Print ONLY the expanded URL."
        ),
        "expected_output": "https://spark1.local:8888/api/v1",
    },

    # ── Category C: 10 Sandboxed Code Mode / Multi-Step Tool-Filtering Tasks ──
    {
        "id": "cm-01-api-json-peek",
        "category": "codemode",
        "block": "json-peek",
        "fixture": "api_200kb.json",
        "description": "Inspect the 200 KB JSON API array file and report array length and first-item keys.",
        "expected_output": "type=array len=500 item-keys=build_sha,id,notes,owner,p50_ms,p99_ms,region,rps,service,status",
    },
    {
        "id": "cm-02-api-degraded-filter",
        "category": "codemode",
        "block": None,
        "fixture": "api_200kb.json",
        "description": "Filter the 200 KB JSON API array for services with p99_ms > 250 and report count + names.",
        "expected_output": "degraded=5 [api-node-041:500,api-node-129:440,api-node-244:500,api-node-388:440,api-node-491:400]",
    },
    {
        "id": "cm-03-logs-5000-anomalies",
        "category": "codemode",
        "block": "log-anomalies",
        "fixture": "prod_5000.log",
        "description": "Scan a 5,000-line production log for PANIC/ERROR/WARN counts and distinct anomaly patterns.",
        "expected_output": "lines=5000 panic=1 error=15 warn=25 distinct=4",
    },
    {
        "id": "cm-04-cargo-test-4000-summary",
        "category": "codemode",
        "block": "test-summary",
        "fixture": "cargo_4000.log",
        "description": "Summarise a 4,000-line cargo test log to exact pass/fail totals and failing test names.",
        "expected_output": "passed=3994 failed=3",
    },
    {
        "id": "cm-05-jsonl-3000-stats",
        "category": "codemode",
        "block": "jsonl-stats",
        "fixture": "events_3000.jsonl",
        "description": "Scan a 3,000-line JSONL stream for valid/malformed line counts and `level` frequency.",
        "expected_output": "total=3000 valid=2988 bad=12 level:[error=150,info=2391,warn=447]",
    },
    {
        "id": "cm-06-csv-5000-rollup",
        "category": "codemode",
        "block": "csv-rollup",
        "fixture": "sales_5000.csv",
        "description": "Group a 5,000-row regional sales CSV by column 0 and sum column 1.",
        "expected_output": "rows=5000 groups=5 [central=30000.00,east=20000.00,north=10000.00,south=15000.00,west=25000.00]",
    },
    {
        "id": "cm-07-csv-multifile-merge",
        "category": "codemode",
        "block": None,
        "fixture": "q1.csv+q2.csv+q3.csv",
        "description": "Aggregate 3 quarterly department spend CSVs (3,000 rows total) under --ro-dir.",
        "expected_output": "infra=15000,ml=15750,ops=16500,sec=17250",
    },
    {
        "id": "cm-08-git-diff-2500-stat",
        "category": "codemode",
        "block": "diff-stat",
        "fixture": "changes_2500.diff",
        "description": "Summarise a 2,500-line unified git diff across 8 files (+added/-deleted lines).",
        "expected_output": "files=8 +124 -39",
    },
    {
        "id": "cm-09-ccr-spill-1500",
        "category": "codemode",
        "block": None,
        "fixture": "synthetic-ccr-1500",
        "description": "Spill an oversized 1,500-line stdout dump to ~/.ilo/ccr/<sha256>.out with intact receipt hash.",
        "expected_output": "[CCR spilled:",
    },
    {
        "id": "cm-10-graph-slice-60fn",
        "category": "codemode",
        "block": None,
        "fixture": "large_module.@",
        "description": "Slice a 60-function .@ module around `score-metric` within a 300-token budget via ilo_graph_slice.",
        "expected_output": "score-metric",
    },
]


def ngrams(text: str, n: int = 5) -> set[tuple[str, ...]]:
    toks = re.findall(r"[a-z0-9]+", text.lower())
    return {tuple(toks[i : i + n]) for i in range(max(0, len(toks) - n + 1))}


def main() -> None:
    assert len(TASKS) == 30, f"expected 30 tasks, got {len(TASKS)}"
    OUT_JSON.write_text(json.dumps(TASKS, indent=2) + "\n")

    # Anti-leakage audit against all ilo-finetune training corpora & prior eval sets
    eval_ngrams = {t["id"]: ngrams(t["description"], 5) for t in TASKS}
    eval_expected = {t["expected_output"].strip() for t in TASKS if len(t["expected_output"].strip()) > 6}

    train_root = Path("/Users/dan/code/future-of-agents/ilo-finetune/data")
    checked_files = 0
    checked_rows = 0
    leaks = []
    for p in sorted(train_root.rglob("*.jsonl")):
        checked_files += 1
        for idx, line in enumerate(p.read_text(errors="ignore").splitlines()):
            if not line.strip():
                continue
            checked_rows += 1
            low = line.lower()
            # Check exact long expected output OR >= 6 overlapping 5-grams with any iloBench prompt
            for t in TASKS:
                if len(t["expected_output"]) > 10 and t["expected_output"].lower() in low:
                    leaks.append((p.name, idx, t["id"], "exact_expected"))
                elif len(eval_ngrams[t["id"]] & ngrams(line, 5)) >= 6:
                    leaks.append((p.name, idx, t["id"], "5gram_overlap"))

    print(
        f"Wrote {OUT_JSON} ({len(TASKS)} tasks: 10 algo + 10 etl + 10 codemode). "
        f"Anti-leakage audit: {checked_files} training jsonl files, {checked_rows} rows -> {len(leaks)} leaks."
    )
    if leaks:
        print("LEAKS FOUND:", leaks[:10])
        raise SystemExit(1)


if __name__ == "__main__":
    main()
