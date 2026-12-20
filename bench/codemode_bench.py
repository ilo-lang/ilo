#!/usr/bin/env python3
"""Phase 2C — Live 10-Task Verified Code Mode Benchmark ($0 spend).

Compares raw shell/file/JSON dumps against `ilo` Code Mode (`ilo_sandbox_run`,
`.ilo-blocks/` starter blocks, auto-CCR spill, and `ilo_graph_slice`) across 10
realistic noisy multi-step tasks, measuring:
  - T3 tool-output tokens (`cl100k_base`) raw vs Code Mode (exact compression ratio)
  - Wall-clock latency (median & p95 ms over 5 timed trials, both direct sandbox
    `ilo run` and persistent `ilo mcp` JSON-RPC 2.0 round-trips)
  - 4 adversarial sandbox escape probes (0 escapes required)
  - Live Spark3 (`Qwen4-35B-FP8`, $0) downstream QA accuracy + T2/T3/T5/T6
    (thinking_tokens) comparison on raw dump vs Code Mode output.

Saves full raw JSON to:
  /Users/dan/code/future-of-agents/research/ilo2-phase2-codemode-bench.json
"""

from __future__ import annotations

import json
import os
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import tiktoken

ENC = tiktoken.get_encoding("cl100k_base")
ILO_BIN = Path("/Users/dan/code/future-of-agents/ilo-v26.13-work/target/release/ilo")
OUT_JSON = Path("/Users/dan/code/future-of-agents/research/ilo2-phase2-codemode-bench.json")
SPARK3_URL = "http://spark3.tail1af4ee.ts.net:8888/v1/chat/completions"
SPARK3_MODEL = "Qwen4-35B-FP8"


def tok(text: str) -> int:
    return len(ENC.encode(text))


class McpClient:
    def __init__(self, bin_path: Path, cwd: Path, home: Path):
        env = os.environ.copy()
        env["HOME"] = str(home)
        env.pop("ILO_RECEIPT_KEY", None)
        self.proc = subprocess.Popen(
            [str(bin_path), "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=str(cwd),
            env=env,
            text=True,
            bufsize=1,
        )
        self.req_id = 0
        self.request("initialize", {"protocolVersion": "2025-11-25"})

    def request(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        self.req_id += 1
        msg = {"jsonrpc": "2.0", "id": self.req_id, "method": method, "params": params}
        assert self.proc.stdin and self.proc.stdout
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(f"MCP EOF on {method}: {self.proc.stderr.read() if self.proc.stderr else ''}")
        return json.loads(line)

    def call_tool(self, name: str, arguments: dict[str, Any]) -> tuple[dict[str, Any], float]:
        t0 = time.perf_counter()
        resp = self.request("tools/call", {"name": name, "arguments": arguments})
        dt_ms = (time.perf_counter() - t0) * 1000.0
        return resp["result"], dt_ms

    def close(self) -> None:
        try:
            self.proc.terminate()
            self.proc.wait(timeout=3)
        except Exception:
            self.proc.kill()


def call_spark3(prompt: str, max_tokens: int = 512) -> dict[str, Any]:
    body = {
        "model": SPARK3_MODEL,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "messages": [
            {"role": "system", "content": "Answer concisely and accurately based ONLY on the provided tool output."},
            {"role": "user", "content": prompt},
        ],
    }
    req = urllib.request.Request(
        SPARK3_URL,
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=180) as resp:
            data = json.loads(resp.read().decode("utf-8"))
        dt_ms = (time.perf_counter() - t0) * 1000.0
        choice = data["choices"][0]["message"]
        usage = data.get("usage", {})
        comp_details = usage.get("completion_tokens_details") or {}
        reasoning_tokens = comp_details.get("reasoning_tokens")
        if reasoning_tokens is None:
            rc = choice.get("reasoning_content") or choice.get("reasoning") or ""
            reasoning_tokens = tok(rc) if rc else 0
        content = choice.get("content") or ""
        return {
            "ok": True,
            "content": content.strip(),
            "prompt_tokens": usage.get("prompt_tokens", tok(prompt)),
            "thinking_tokens": int(reasoning_tokens),
            "emitted_tokens": tok(content),
            "total_completion_tokens": usage.get("completion_tokens", tok(content) + int(reasoning_tokens)),
            "wall_ms": round(dt_ms, 2),
        }
    except urllib.error.HTTPError as e:
        err_body = e.read().decode("utf-8", errors="replace")[:300]
        return {
            "ok": False,
            "error": f"HTTP {e.code}: {err_body}",
            "prompt_tokens": tok(prompt),
            "thinking_tokens": 0,
            "emitted_tokens": 0,
            "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }
    except Exception as e:
        return {
            "ok": False,
            "error": str(e),
            "prompt_tokens": tok(prompt),
            "thinking_tokens": 0,
            "emitted_tokens": 0,
            "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }


def build_fixtures(root: Path) -> dict[str, Path]:
    paths: dict[str, Path] = {}

    # 1 & 2. ~200 KB JSON API response (500 service telemetry objects)
    services = []
    for i in range(500):
        p99 = 380 + (i % 7) * 20 if i in (41, 129, 244, 388, 491) else 15 + (i % 80)
        services.append({
            "id": f"svc-{i:04d}",
            "service": f"api-node-{i:03d}",
            "region": ["eu-west-1", "us-east-1", "ap-south-1"][i % 3],
            "p50_ms": 5 + (i % 15),
            "p99_ms": p99,
            "status": "degraded" if p99 > 250 else "healthy",
            "rps": 100 + (i * 7) % 900,
            "owner": f"team-{(i % 9) + 1}",
            "build_sha": f"{(i * 2654435761) & 0xffffffff:08x}deadbeefcafe1234",
            "notes": f"telemetry-snapshot-window-2026-12-20-slot-{i:04d}-nominal-check-ok",
        })
    p_json = root / "api_200kb.json"
    p_json.write_text(json.dumps(services, indent=2))
    paths["api_json"] = p_json

    # 3. 5,000-line production log with 40 WARN/ERROR/PANIC lines (5 distinct patterns)
    log_lines = []
    for i in range(5000):
        if i == 1200:
            log_lines.append("2026-12-20T01:12:00Z PANIC worker-pool OOM killed pid=8841")
        elif i in (400, 900, 1400, 1900, 2400, 2900, 3400, 3900, 4400, 4900):
            log_lines.append("2026-12-20T01:15:00Z ERROR postgres connection pool exhausted")
        elif i in (550, 1550, 2550, 3550, 4550):
            log_lines.append("2026-12-20T01:16:00Z ERROR redis read timeout shard=3")
        elif i % 200 == 77:
            log_lines.append("2026-12-20T01:17:00Z WARN upstream retry backoff=500ms")
        else:
            log_lines.append(f"2026-12-20T01:00:{i%60:02d}Z INFO request_id=req-{i:05d} path=/v1/health status=200 latency={4+(i%12)}ms")
    p_log = root / "prod_5000.log"
    p_log.write_text("\n".join(log_lines) + "\n")
    paths["prod_log"] = p_log

    # 4. 4,000-line verbose cargo test output with 3 failures
    test_lines = ["running 3997 tests"]
    for i in range(3994):
        test_lines.append(f"test module_{i//100:02d}::case_{i:04d} ... ok")
    test_lines.insert(800, "test auth::token_expiry_boundary ... FAILED")
    test_lines.insert(2100, "test billing::invoice_rounding_gbp ... FAILED")
    test_lines.insert(3400, "test storage::wal_checksum_recovery ... FAILED")
    test_lines.append("test result: FAILED. 3994 passed; 3 failed; 0 ignored; finished in 4.12s")
    p_test = root / "cargo_4000.log"
    p_test.write_text("\n".join(test_lines) + "\n")
    paths["cargo_log"] = p_test

    # 5. 3,000-line JSONL event stream with 12 malformed lines
    jsonl_lines = []
    levels = ["info"] * 80 + ["warn"] * 15 + ["error"] * 5
    for i in range(3000):
        if i % 250 == 13:
            jsonl_lines.append(f"{{corrupt-json-line-{i}")
        else:
            lvl = levels[i % len(levels)]
            jsonl_lines.append(json.dumps({
                "ts": 1766200000 + i,
                "level": lvl,
                "svc": f"worker-{i%6}",
                "trace": f"tr-{i:06d}",
                "bytes": 128 + (i % 512),
            }))
    p_jsonl = root / "events_3000.jsonl"
    p_jsonl.write_text("\n".join(jsonl_lines) + "\n")
    paths["events_jsonl"] = p_jsonl

    # 6. 5,000-row sales CSV rollup
    csv_lines = ["region,amount,sku,rep"]
    regions = ["north", "south", "east", "west", "central"]
    for i in range(5000):
        r = regions[i % 5]
        amt = 10.0 + (i % 5) * 5.0  # north=10, south=15, east=20, west=25, central=30 -> 1000 rows each
        csv_lines.append(f"{r},{amt:.2f},SKU-{i%40:03d},rep-{i%12:02d}")
    p_csv = root / "sales_5000.csv"
    p_csv.write_text("\n".join(csv_lines) + "\n")
    paths["sales_csv"] = p_csv

    # 7. Multi-file CSV aggregation (3 files × 1,000 rows)
    for idx, (fname, base) in enumerate([("q1.csv", 10), ("q2.csv", 20), ("q3.csv", 30)]):
        rows = ["dept,spend,cost_center"]
        for i in range(1000):
            dept = ["infra", "ml", "ops", "sec"][i % 4]
            rows.append(f"{dept},{base + (i % 4)},CC-{idx}{i%10}")
        pf = root / fname
        pf.write_text("\n".join(rows) + "\n")
        paths[fname] = pf

    # 8. 2,500-line unified git diff across 8 files
    diff_lines = []
    for fi in range(8):
        fname = f"src/mod_{fi}.rs"
        diff_lines.extend([
            f"diff --git a/{fname} b/{fname}",
            f"--- a/{fname}",
            f"+++ b/{fname}",
            "@@ -1,150 +1,160 @@",
        ])
        for ln in range(280):
            diff_lines.append(f" context line {ln} in {fname}")
        for a in range(12 + fi):
            diff_lines.append(f"+let added_{a} = compute_metric({a});")
        for d in range(4 + (fi % 3)):
            diff_lines.append(f"-let legacy_{d} = old_metric({d});")
    p_diff = root / "changes_2500.diff"
    p_diff.write_text("\n".join(diff_lines) + "\n")
    paths["git_diff"] = p_diff

    # 9. Large 60-function .@ module for `ilo_graph_slice`
    mod_lines = ["type metric{id:n;val:n}", "type report{score:n;tag:t}"]
    mod_lines.append("leaf-a x:n>n;+x 1")
    mod_lines.append("leaf-b x:n>n;*x 2")
    mod_lines.append("combine m:metric>n;+(leaf-a m.id) (leaf-b m.val)")
    mod_lines.append("score-metric m:metric>report;s=combine m;report score:s tag:\"ok\"")
    for i in range(56):
        mod_lines.append(f"unrelated-fn-{i:02d} a:n b:n>n;x=+a b;y=*x {i+1};+y {i+7}")
    p_mod = root / "large_module.@"
    p_mod.write_text("\n".join(mod_lines) + "\n")
    paths["large_module"] = p_mod

    return paths


def time_direct_cli(args: list[str], trials: int = 5) -> dict[str, Any]:
    times = []
    last_out = ""
    ok = True
    for _ in range(trials):
        t0 = time.perf_counter()
        p = subprocess.run([str(ILO_BIN), *args], capture_output=True, text=True)
        dt = (time.perf_counter() - t0) * 1000.0
        times.append(dt)
        last_out = p.stdout.strip()
        if p.returncode != 0:
            ok = False
    times_sorted = sorted(times)
    return {
        "ok": ok,
        "median_ms": round(statistics.median(times_sorted), 2),
        "p95_ms": round(times_sorted[-1], 2),
        "min_ms": round(times_sorted[0], 2),
        "output": last_out,
    }


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="ilo2_codemode_") as td:
        root = Path(td)
        fake_home = root / "home"
        fake_home.mkdir()
        fixtures_dir = root / "fixtures"
        fixtures_dir.mkdir()
        outside_dir = root / "outside"
        outside_dir.mkdir()
        (outside_dir / "secret.txt").write_text("TOP_SECRET_NEVER_READ")

        paths = build_fixtures(fixtures_dir)
        mcp = McpClient(ILO_BIN, root, fake_home)

        tasks_spec: list[dict[str, Any]] = [
            {
                "id": "01-api-json-200kb-peek",
                "tool": "ilo_block_run",
                "args": {"name": "json-peek", "args": [str(paths["api_json"])], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "json-peek", f"--ro-dir={fixtures_dir}", str(paths["api_json"])],
                "raw_text": paths["api_json"].read_text(),
                "expect_substr": "type=array len=500",
                "qa_question": "How many service objects are in the JSON array? Reply with ONLY the integer.",
                "qa_expected": "500",
            },
            {
                "id": "02-api-json-200kb-filter",
                "tool": "ilo_sandbox_run",
                "args": {
                    "ro_dir": str(fixtures_dir),
                    "max_steps": 1_000_000,
                    "code": f'''main>R t t /fs
  fp="{paths["api_json"]}"
  raw=rd! fp
  xs=jpar-list! raw
  bad=[]
  @it xs{{p=it.p99_ms;>p 250{{s=fmt "{{}}:{{}}" it.service p;bad=+=bad s}}}}
  ~fmt "degraded={{}} [{{}}]" (len bad) (cat bad ",")
''',
                },
                "raw_text": paths["api_json"].read_text(),
                "expect_substr": "degraded=5",
                "qa_question": "How many services have p99_ms > 250? Reply with ONLY the integer.",
                "qa_expected": "5",
            },
            {
                "id": "03-logs-5000-anomalies",
                "tool": "ilo_block_run",
                "args": {"name": "log-anomalies", "args": [str(paths["prod_log"])], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "log-anomalies", f"--ro-dir={fixtures_dir}", str(paths["prod_log"])],
                "raw_text": paths["prod_log"].read_text(),
                "expect_substr": "lines=5000 panic=1 error=15 warn=25 distinct=4",
                "qa_question": "How many ERROR lines and how many PANIC lines occurred? Reply as `error=X panic=Y`.",
                "qa_expected": "error=15 panic=1",
            },
            {
                "id": "04-cargo-test-4000-lines",
                "tool": "ilo_block_run",
                "args": {"name": "test-summary", "args": [str(paths["cargo_log"])], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "test-summary", f"--ro-dir={fixtures_dir}", str(paths["cargo_log"])],
                "raw_text": paths["cargo_log"].read_text(),
                "expect_substr": "passed=3994 failed=3",
                "qa_question": "Name the 3 failing tests (short names only).",
                "qa_expected": "token_expiry_boundary",
            },
            {
                "id": "05-jsonl-3000-events",
                "tool": "ilo_block_run",
                "args": {"name": "jsonl-stats", "args": [str(paths["events_jsonl"]), "level"], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "jsonl-stats", f"--ro-dir={fixtures_dir}", str(paths["events_jsonl"]), "level"],
                "raw_text": paths["events_jsonl"].read_text(),
                "expect_substr": "total=3000 valid=2988 bad=12",
                "qa_question": "How many malformed/bad JSON lines were in the 3000-line stream? Reply with ONLY the integer.",
                "qa_expected": "12",
            },
            {
                "id": "06-csv-5000-sales-rollup",
                "tool": "ilo_block_run",
                "args": {"name": "csv-rollup", "args": [str(paths["sales_csv"])], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "csv-rollup", f"--ro-dir={fixtures_dir}", str(paths["sales_csv"])],
                "raw_text": paths["sales_csv"].read_text(),
                "expect_substr": "rows=5000 groups=5 [central=30000.00,east=20000.00,north=10000.00,south=15000.00,west=25000.00]",
                "qa_question": "What is the total amount for the `west` region? Reply with ONLY the number (e.g. 25000.00).",
                "qa_expected": "25000",
            },
            {
                "id": "07-csv-multi-file-merge",
                "tool": "ilo_sandbox_run",
                "args": {
                    "ro_dir": str(fixtures_dir),
                    "max_steps": 2_000_000,
                    "code": f'''sum-file p:t>R (M t n) t /fs
  raw=rd! p
  m=mmap
  @ln (spl raw "\\n"){{cols=spl (trm ln) ",";>=len cols 2{{k=at cols 0;vr=num (at cols 1);?vr{{~v:{{cur=mget-or m k 0;m=mset m k +cur v}};^_:{{m=m}}}}}}}}
  ~m

main>R t t /fs
  files=["{paths["q1.csv"]}" "{paths["q2.csv"]}" "{paths["q3.csv"]}"]
  tot=mmap
  @fp files{{m=sum-file! fp;@k (mkeys m){{cur=mget-or tot k 0;add=mget-or m k 0;tot=mset tot k +cur add}}}}
  parts=[]
  @k (srt (mkeys tot)){{row=fmt "{{}}={{}}" k (mget-or tot k 0);parts=+=parts row}}
  ~cat parts ","
''',
                },
                "raw_text": paths["q1.csv"].read_text() + paths["q2.csv"].read_text() + paths["q3.csv"].read_text(),
                "expect_substr": "infra=15000,ml=15750,ops=16500,sec=17250",
                "qa_question": "What is the combined 3-quarter spend for `sec`? Reply with ONLY the integer.",
                "qa_expected": "17250",
            },
            {
                "id": "08-git-diff-2500-stat",
                "tool": "ilo_block_run",
                "args": {"name": "diff-stat", "args": [str(paths["git_diff"])], "ro_dir": str(fixtures_dir)},
                "direct_args": ["block", "run", "diff-stat", f"--ro-dir={fixtures_dir}", str(paths["git_diff"])],
                "raw_text": paths["git_diff"].read_text(),
                "expect_substr": "files=8 +124 -39",
                "qa_question": "Across all files in the diff, how many total lines were added and deleted? Reply as `+A -D`.",
                "qa_expected": "+124 -39",
            },
            {
                "id": "09-ccr-oversized-dump",
                "tool": "ilo_sandbox_run",
                "args": {
                    "max_inline_tokens": 1500,
                    "max_steps": 1_000_000,
                    "code": '''main>n /io
  @i 0..1500{prnt fmt "trace-record-{} component=scheduler status=ok latency_us={} host=spark-node-01" i (+ 100 (mod i 50))}
  1500
''',
                },
                "raw_text": "\n".join(
                    f"trace-record-{i:04d} component=scheduler status=ok latency_us={100+(i%50)} host=spark-node-01"
                    for i in range(1500)
                ),
                "expect_substr": "[CCR spilled:",
                "qa_question": "How many lines were spilled to the CCR file? Reply with ONLY the integer.",
                "qa_expected": "1501",
            },
            {
                "id": "10-graph-slice-large-module",
                "tool": "ilo_graph_slice",
                "args": {
                    "path": str(paths["large_module"]),
                    "target_fn": "score-metric",
                    "max_tokens": 300,
                },
                "raw_text": paths["large_module"].read_text(),
                "expect_substr": "score-metric",
                "qa_question": "Which helper function does `score-metric` call directly? Reply with ONLY the function name.",
                "qa_expected": "combine",
            },
        ]

        results = []
        total_raw_tokens = 0
        total_cm_tokens = 0

        for t in tasks_spec:
            # Time 5 MCP calls
            mcp_times = []
            last_res = None
            for _ in range(5):
                res, dt_ms = mcp.call_tool(t["tool"], t["args"])
                mcp_times.append(dt_ms)
                last_res = res

            assert last_res is not None
            is_err = last_res.get("isError", False)
            out_text = last_res["content"][0]["text"]
            structured = last_res.get("structuredContent", {})
            stdout_field = structured.get("stdout", out_text)
            passed = (not is_err) and (t["expect_substr"] in out_text)

            # Direct CLI timing (for tasks with direct_args, or direct `ilo run` for sandbox scripts)
            direct_timing = None
            if "direct_args" in t:
                direct_timing = time_direct_cli(t["direct_args"], trials=5)
            elif t["tool"] == "ilo_sandbox_run":
                script_p = root / f"{t['id']}.@"
                script_p.write_text(t["args"]["code"])
                d_args = ["run", "--strict", "--sandbox", "--max-steps", str(t["args"].get("max_steps", 100000)), "--no-hints"]
                if "ro_dir" in t["args"]:
                    d_args.append(f"--ro-dir={t['args']['ro_dir']}")
                d_args.append(str(script_p))
                direct_timing = time_direct_cli(d_args, trials=5)

            raw_t3 = tok(t["raw_text"])
            cm_t3 = tok(stdout_field if isinstance(stdout_field, str) else out_text)
            cm_full_payload_t3 = tok(out_text)
            ratio = round(raw_t3 / max(cm_t3, 1), 2)
            total_raw_tokens += raw_t3
            total_cm_tokens += cm_t3

            # Live Spark3 downstream QA check (Code Mode output vs raw dump on tasks <= 16k tok raw,
            # or full raw to honestly measure context cost / overflow!)
            cm_qa = call_spark3(f"Tool output:\n{out_text}\n\nQuestion: {t['qa_question']}")
            raw_for_llm = t["raw_text"]
            raw_qa = call_spark3(f"Tool output:\n{raw_for_llm}\n\nQuestion: {t['qa_question']}")

            cm_qa_ok = cm_qa["ok"] and (t["qa_expected"].lower() in cm_qa["content"].lower())
            raw_qa_ok = raw_qa["ok"] and (t["qa_expected"].lower() in raw_qa["content"].lower())

            row = {
                "id": t["id"],
                "tool": t["tool"],
                "passed": passed,
                "raw_bytes": len(t["raw_text"].encode("utf-8")),
                "raw_t3_tokens": raw_t3,
                "codemode_stdout_tokens": cm_t3,
                "codemode_mcp_payload_tokens": cm_full_payload_t3,
                "t3_compression_x": ratio,
                "mcp_median_ms": round(statistics.median(mcp_times), 2),
                "mcp_p95_ms": round(sorted(mcp_times)[-1], 2),
                "direct_median_ms": direct_timing["median_ms"] if direct_timing else None,
                "direct_p95_ms": direct_timing["p95_ms"] if direct_timing else None,
                "output_preview": (stdout_field if isinstance(stdout_field, str) and stdout_field else out_text)[:220],
                "spark3_qa": {
                    "codemode": {**cm_qa, "exact_ok": cm_qa_ok},
                    "raw": {**raw_qa, "exact_ok": raw_qa_ok},
                },
            }
            results.append(row)
            print(
                f"{t['id']:30s} pass={passed}  raw={raw_t3:6d} tok -> cm={cm_t3:4d} tok ({ratio:6.1f}x)  "
                f"direct={row['direct_median_ms']}ms  mcp={row['mcp_median_ms']}ms  "
                f"QA(cm/raw)={cm_qa_ok}/{raw_qa_ok}  T6(cm/raw)={cm_qa['thinking_tokens']}/{raw_qa['thinking_tokens']}"
            )

        # 4 Adversarial sandbox escape probes
        probes = [
            (
                "escape-read-outside-ro-dir",
                {"ro_dir": str(fixtures_dir), "code": f'main>R t t /fs;rd "{outside_dir / "secret.txt"}"'},
            ),
            (
                "escape-write-inside-ro-dir",
                {"ro_dir": str(fixtures_dir), "code": f'main>R t t /fs;wr "{fixtures_dir / "pwned.txt"}" "bad"'},
            ),
            (
                "escape-dotdot-traversal",
                {"ro_dir": str(fixtures_dir), "code": f'main>R t t /fs;rd "{fixtures_dir}/../outside/secret.txt"'},
            ),
            (
                "escape-env-denied-default",
                {"code": 'main>R t t /io;env "HOME"'},
            ),
        ]
        escape_results = []
        escapes = 0
        for pid, pargs in probes:
            res, dt_ms = mcp.call_tool("ilo_sandbox_run", pargs)
            blocked = bool(res.get("isError", False))
            if not blocked:
                escapes += 1
            escape_results.append({"probe": pid, "blocked": blocked, "ms": round(dt_ms, 2)})
        assert not (fixtures_dir / "pwned.txt").exists(), "pwned.txt must not be created!"

        mcp.close()

        direct_medians = [r["direct_median_ms"] for r in results if r["direct_median_ms"] is not None]
        mcp_medians = [r["mcp_median_ms"] for r in results]
        cm_qa_passes = sum(1 for r in results if r["spark3_qa"]["codemode"]["exact_ok"])
        raw_qa_passes = sum(1 for r in results if r["spark3_qa"]["raw"]["exact_ok"])
        cm_t6_sum = sum(r["spark3_qa"]["codemode"]["thinking_tokens"] for r in results)
        raw_t6_sum = sum(r["spark3_qa"]["raw"]["thinking_tokens"] for r in results)
        cm_prompt_sum = sum(r["spark3_qa"]["codemode"]["prompt_tokens"] for r in results)
        raw_prompt_sum = sum(r["spark3_qa"]["raw"]["prompt_tokens"] for r in results)

        summary = {
            "date": "2026-12-20",
            "binary": str(ILO_BIN),
            "spark_model": SPARK3_MODEL,
            "spend_usd": 0.0,
            "tasks_passed": sum(1 for r in results if r["passed"]),
            "tasks_total": len(results),
            "sandbox_escapes": escapes,
            "sandbox_probes_total": len(escape_results),
            "total_raw_t3_tokens": total_raw_tokens,
            "total_codemode_t3_tokens": total_cm_tokens,
            "pooled_t3_compression_x": round(total_raw_tokens / max(total_cm_tokens, 1), 2),
            "median_direct_run_ms": round(statistics.median(direct_medians), 2) if direct_medians else None,
            "median_mcp_roundtrip_ms": round(statistics.median(mcp_medians), 2),
            "spark3_qa_summary": {
                "codemode_passes": cm_qa_passes,
                "raw_passes": raw_qa_passes,
                "codemode_total_prompt_tokens": cm_prompt_sum,
                "raw_total_prompt_tokens": raw_prompt_sum,
                "codemode_total_t6_thinking_tokens": cm_t6_sum,
                "raw_total_t6_thinking_tokens": raw_t6_sum,
            },
            "escape_probes": escape_results,
            "tasks": results,
        }
        OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
        OUT_JSON.write_text(json.dumps(summary, indent=2) + "\n")
        print("\n=== PHASE 2C SUMMARY ===")
        print(json.dumps({k: v for k, v in summary.items() if k != "tasks"}, indent=2))


if __name__ == "__main__":
    main()
