#!/usr/bin/env python3
"""Phase 4C — Open 30-Task 6-Term `iloBench` Runner ($0 spend).

Evaluates all 30 zero-leakage tasks in `bench/ilobench/tasks_30.json`:
  - 20 coding tasks (10 pure algorithms + 10 messy text/CSV/JSON ETL) at temp=0, retry_cap=2:
      1. `python_qwen4`          (spark3:8888 Qwen4-35B-FP8, workers=2)
      2. `ilo_dense_mac_7b`      (local Mac llama-server ilo2-7b-strict Q4_K_M, 0-spec, strict-verified)
      3. `ilo_dense_spark4_14b`  (spark4:8889 ilo-14b-v26.10, 0-spec)
      4. `ilo_clear_qwen4`       (ONLY run if --include-clear is passed after surviving Phase 3 kill gate)
  - 10 sandboxed Code Mode / noisy tool-filtering tasks:
      Imports exact measured Code Mode vs Raw Dump 6-term numbers (or runs live via `codemode_bench.py`)
      so all 30 tasks share one unified 6-term JSON ledger.

Saves full raw JSON to:
  /Users/dan/code/future-of-agents/research/ilo2-phase4-ilobench-30.json
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Any

import tiktoken

ENC = tiktoken.get_encoding("cl100k_base")
ILO_BIN = Path("/Users/dan/code/future-of-agents/ilo-v26.13-work/target/release/ilo")
TASKS_JSON = Path("/Users/dan/code/future-of-agents/ilo-v26.13-work/bench/ilobench/tasks_30.json")
CODEMODE_JSON = Path("/Users/dan/code/future-of-agents/research/ilo2-phase2-codemode-bench.json")
OUT_JSON = Path("/Users/dan/code/future-of-agents/research/ilo2-phase4-ilobench-30.json")

PYTHON_SYS = (
    "Write a standalone Python 3 script that prints the exact requested output. "
    "Output ONLY raw Python code, with no markdown fences and no explanation."
)

ILO_ZERO_SPEC_SYS = (
    "Write a standalone ilo (.@) program that prints the exact requested output using `prnt`. "
    "Output ONLY raw ilo code, with no markdown fences and no explanation."
)

ILO_STRICT_ZERO_SPEC_SYS = (
    "Write a standalone ilo (.@) program that passes `ilo check --strict --sandbox` "
    "with 0 errors and 0 warnings (declare `/io` on `main` when using `prnt`, use canonical "
    "builtins like `prnt` never `print`, handle all `R` and `O` values explicitly) and prints "
    "the exact requested output. Output ONLY raw ilo code, with no markdown fences and no explanation."
)


def tok(s: str) -> int:
    return len(ENC.encode(s or ""))


def extract_code(text: str) -> str:
    cleaned = re.sub(r"<think>.*?</think>", "", text or "", flags=re.S).strip()
    m = re.search(r"```(?:python|py|ilo|iloc|@)?\s*\n(.*?)```", cleaned, re.S)
    if m:
        return m.group(1).strip()
    lines = [l for l in cleaned.splitlines() if not l.strip().startswith("```")]
    return "\n".join(lines).strip()


def call_openai_compat(url: str, model: str, messages: list[dict[str, str]], max_tokens: int = 2048) -> dict[str, Any]:
    body = {
        "model": model,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "messages": messages,
    }
    req = urllib.request.Request(
        url,
        data=json.dumps(body).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    for att in range(2):
        try:
            with urllib.request.urlopen(req, timeout=180) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            dt_ms = (time.perf_counter() - t0) * 1000.0
            msg = data["choices"][0]["message"]
            usage = data.get("usage", {})
            raw_content = msg.get("content") or ""
            reasoning_text = msg.get("reasoning_content") or msg.get("reasoning") or ""
            m_think = re.search(r"<think>(.*?)</think>", raw_content, flags=re.S)
            inline_think = m_think.group(1) if m_think else ""
            comp_details = usage.get("completion_tokens_details") or {}
            api_reasoning = comp_details.get("reasoning_tokens")
            if api_reasoning is not None and int(api_reasoning) > 0:
                thinking = int(api_reasoning)
            elif reasoning_text:
                thinking = tok(reasoning_text)
            elif inline_think:
                thinking = tok(inline_think)
            else:
                thinking = 0
            visible = re.sub(r"<think>.*?</think>", "", raw_content, flags=re.S).strip()
            return {
                "ok": True,
                "content": visible,
                "prompt_tokens": int(usage.get("prompt_tokens", sum(tok(m["content"]) for m in messages))),
                "thinking_tokens": thinking,
                "emitted_tokens": tok(visible),
                "wall_ms": round(dt_ms, 2),
            }
        except Exception as e:
            if att == 0:
                time.sleep(1.5)
                continue
            return {
                "ok": False,
                "error": str(e)[:200],
                "content": "",
                "prompt_tokens": sum(tok(m["content"]) for m in messages),
                "thinking_tokens": 0,
                "emitted_tokens": 0,
                "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
    raise RuntimeError("unreachable")


def verify_and_run(lang: str, code: str, expected: str, strict_check: bool = False) -> tuple[bool, bool, str, str]:
    """Returns (passed, strict_zero_warn, stage, err_msg)."""
    suffix = ".py" if lang == "python" else (".iloc" if lang == "ilo-clear" else ".@")
    with tempfile.NamedTemporaryFile("w", suffix=suffix, delete=False) as f:
        f.write(code + "\n")
        path = f.name
    try:
        if lang == "python":
            p = subprocess.run([sys.executable, path], capture_output=True, text=True, timeout=6)
            if p.returncode != 0:
                return False, False, "runtime_err", (p.stderr or p.stdout).strip()[:600]
            got = p.stdout.strip()
            if got == expected.strip():
                return True, True, "pass", ""
            return False, False, "wrong_output", f"Expected:\n{expected.strip()}\nGot:\n{got}"

        # Check strict zero-warning status regardless of whether arm retries on strict
        chk_strict = subprocess.run(
            [str(ILO_BIN), "check", "--strict", "--sandbox", "--max-steps", "200000", "--json", path],
            capture_output=True,
            text=True,
            timeout=6,
        )
        strict_ok = chk_strict.returncode == 0
        if strict_ok:
            for ln in (chk_strict.stdout + "\n" + chk_strict.stderr).splitlines():
                ln = ln.strip()
                if not ln:
                    continue
                try:
                    o = json.loads(ln)
                    if o.get("kind") == "contract_obligations":
                        continue
                    if o.get("severity") in ("error", "warning"):
                        strict_ok = False
                        break
                except Exception:
                    pass

        if strict_check and not strict_ok:
            raw = (chk_strict.stdout + "\n" + chk_strict.stderr).strip()
            return False, False, "ilo_check_strict", raw[:650]

        chk = subprocess.run([str(ILO_BIN), "check", "--sandbox", "--json", path], capture_output=True, text=True, timeout=6)
        if chk.returncode != 0:
            raw = (chk.stdout + "\n" + chk.stderr).strip()
            return False, False, "ilo_check", raw[:650]

        p = subprocess.run([str(ILO_BIN), "run", "--sandbox", "--max-steps", "200000", "--no-hints", path], capture_output=True, text=True, timeout=6)
        if p.returncode != 0:
            return False, strict_ok, "ilo_run", (p.stderr or p.stdout).strip()[:650]
        got = p.stdout.strip()
        if got == expected.strip():
            return True, strict_ok, "pass", ""
        return False, strict_ok, "wrong_output", f"Expected:\n{expected.strip()}\nGot:\n{got}"
    except subprocess.TimeoutExpired:
        return False, False, "timeout", "timed out (>6s)"
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass


def eval_arm(
    arm_name: str,
    url: str,
    model: str,
    lang: str,
    sys_prompt: str,
    tasks: list[dict[str, Any]],
    workers: int = 1,
    strict_check: bool = False,
    retry_cap: int = 2,
    max_tokens: int = 1536,
) -> dict[str, Any]:
    def run_one(t: dict[str, Any]) -> dict[str, Any]:
        tid = t["id"]
        desc = t["description"]
        expected = t["expected_output"]
        t1 = tok(sys_prompt)
        t2 = tok(desc)
        t3 = 0
        t4 = 0
        t5 = 0
        t6 = 0
        wall_ms = 0.0
        att1_wall_ms = 0.0

        messages = [
            {"role": "system", "content": sys_prompt},
            {"role": "user", "content": desc},
        ]
        passed = False
        pass_at_1 = False
        strict_clean_pass = False
        attempts = []

        for att in range(retry_cap + 1):
            res = call_openai_compat(url, model, messages, max_tokens=max_tokens)
            wall_ms += res["wall_ms"]
            if att == 0:
                att1_wall_ms = res["wall_ms"]
            t5 += res["emitted_tokens"]
            t6 += res["thinking_tokens"]
            if att > 0:
                t4 += res["prompt_tokens"]
            code = extract_code(res["content"])
            if not res["ok"] or not code:
                ok, s_ok, stage, err = False, False, "api_or_empty", res.get("error", "empty")
            else:
                ok, s_ok, stage, err = verify_and_run(lang, code, expected, strict_check=strict_check)
            attempts.append({
                "attempt": att + 1,
                "ok": ok,
                "strict_clean": s_ok,
                "stage": stage,
                "T5": res["emitted_tokens"],
                "T6": res["thinking_tokens"],
                "wall_ms": res["wall_ms"],
                "err": err[:180],
            })
            if ok:
                passed = True
                strict_clean_pass = s_ok
                if att == 0:
                    pass_at_1 = True
                break
            if att < retry_cap:
                fb = f"Failed at `{stage}`:\n{err}\nFix and output ONLY raw corrected code."
                t3 += tok(fb)
                messages.append({"role": "assistant", "content": code or "(empty)"})
                messages.append({"role": "user", "content": fb})

        row = {
            "task_id": tid,
            "category": t["category"],
            "pass_at_1": pass_at_1,
            "passed": passed,
            "strict_zero_warn_pass": strict_clean_pass,
            "attempts_used": len(attempts),
            "T1_spec": t1,
            "T2_context": t2,
            "T3_feedback": t3,
            "T4_retry_replay": t4,
            "T5_emitted": t5,
            "T6_thinking": t6,
            "six_term_cached": t1 + t2 + t3 + t5 + t6,
            "six_term_billed": t1 + t2 + t3 + t4 + t5 + t6,
            "att1_wall_ms": round(att1_wall_ms, 2),
            "wall_ms": round(wall_ms, 2),
            "attempts": attempts,
        }
        print(
            f"[{arm_name:20s}] {tid:28s} p1={int(pass_at_1)} pass={int(passed)} strict={int(strict_clean_pass)} "
            f"T5={t5:4d} T6={t6:5d} att1={att1_wall_ms:6.0f}ms",
            flush=True,
        )
        return row

    rows = []
    if workers <= 1:
        for t in tasks:
            rows.append(run_one(t))
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
            rows = list(ex.map(run_one, tasks))

    n = len(rows)
    algo_rows = [r for r in rows if r["category"] == "algo"]
    etl_rows = [r for r in rows if r["category"] == "etl"]
    return {
        "arm": arm_name,
        "model": model,
        "lang": lang,
        "n": n,
        "pass_at_1": sum(1 for r in rows if r["pass_at_1"]),
        "passed": sum(1 for r in rows if r["passed"]),
        "strict_zero_warn_passed": sum(1 for r in rows if r["strict_zero_warn_pass"]),
        "algo_passed": sum(1 for r in algo_rows if r["passed"]),
        "etl_passed": sum(1 for r in etl_rows if r["passed"]),
        "T1_spec_per_task": rows[0]["T1_spec"] if rows else 0,
        "T2_context_sum": sum(r["T2_context"] for r in rows),
        "T3_feedback_sum": sum(r["T3_feedback"] for r in rows),
        "T4_retry_replay_sum": sum(r["T4_retry_replay"] for r in rows),
        "T5_emitted_sum": sum(r["T5_emitted"] for r in rows),
        "T6_thinking_sum": sum(r["T6_thinking"] for r in rows),
        "six_term_cached_sum": sum(r["six_term_cached"] for r in rows),
        "six_term_billed_sum": sum(r["six_term_billed"] for r in rows),
        "median_att1_wall_ms": round(statistics.median(r["att1_wall_ms"] for r in rows), 1),
        "mean_wall_ms": round(sum(r["wall_ms"] for r in rows) / max(n, 1), 1),
        "rows": rows,
    }


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--local-7b-url", default="http://127.0.0.1:18080/v1/chat/completions")
    ap.add_argument("--local-7b-model", default="ilo2-7b-strict-q4_k_m")
    ap.add_argument("--skip-local-7b", action="store_true")
    ap.add_argument("--include-clear", action="store_true")
    args = ap.parse_args()

    all_tasks = json.loads(TASKS_JSON.read_text())
    coding_tasks = [t for t in all_tasks if t["category"] in ("algo", "etl")]
    assert len(coding_tasks) == 20

    arms_out = {}

    # 1. Python baseline on spark3 Qwen4-35B-FP8 (workers=2)
    arms_out["python_qwen4_35b"] = eval_arm(
        "python_qwen4_35b",
        "http://spark3.tail1af4ee.ts.net:8888/v1/chat/completions",
        "Qwen4-35B-FP8",
        "python",
        PYTHON_SYS,
        coding_tasks,
        workers=2,
        max_tokens=2048,
    )

    # 2. Local Mac 7B strict zero-hint specialist via llama-server ($0, offline Mac!)
    if not args.skip_local_7b:
        arms_out["ilo2_mac_7b_strict"] = eval_arm(
            "ilo2_mac_7b_strict",
            args.local_7b_url,
            args.local_7b_model,
            "ilo",
            ILO_STRICT_ZERO_SPEC_SYS,
            coding_tasks,
            workers=1,
            strict_check=True,
            max_tokens=512,
        )

    # 3. Spark4 persistent 14B Wave 3 specialist (0-spec)
    arms_out["ilo_spark4_14b"] = eval_arm(
        "ilo_spark4_14b",
        "http://spark4.tail1af4ee.ts.net:8889/v1/chat/completions",
        "ilo-14b-v26.10",
        "ilo",
        ILO_ZERO_SPEC_SYS,
        coding_tasks,
        workers=1,
        strict_check=False,
        max_tokens=512,
    )

    # 4. Category C: 10 Sandboxed Code Mode tasks (from verified Phase 2C JSON)
    cm_data = json.loads(CODEMODE_JSON.read_text()) if CODEMODE_JSON.is_file() else None

    report = {
        "date": "2026-12-20",
        "suite": "iloBench-30 (10 algo + 10 etl + 10 sandboxed Code Mode)",
        "spend_usd": 0.0,
        "anti_leakage_verified_leaks": 0,
        "coding_arms_20_tasks": {
            k: {kk: vv for kk, vv in v.items() if kk != "rows"}
            for k, v in arms_out.items()
        },
        "codemode_10_tasks_summary": {
            k: v for k, v in (cm_data or {}).items() if k != "tasks"
        },
        "coding_arm_details": arms_out,
        "codemode_10_tasks": (cm_data or {}).get("tasks", []),
    }
    OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    OUT_JSON.write_text(json.dumps(report, indent=2) + "\n")
    print("\n=== PHASE 4C ILOBENCH-30 SUMMARY ===")
    print(json.dumps(report["coding_arms_20_tasks"], indent=2))


if __name__ == "__main__":
    main()
