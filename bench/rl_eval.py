#!/usr/bin/env python3
"""Open RLVR evaluation harness (`ilo rl-eval`) for `ilo 2.0`.

Scores candidate `.@` completions deterministically using the compiled `ilo` binary
with ZERO hints/warnings tolerance under `--strict --sandbox --cross-engine`:

  Reward schedule (anti-reward-hacking):
    +1.0  `ilo check --strict --sandbox --json` exits 0 with 0 errors AND 0 warnings/hints
    +2.0  passes exact expected stdout under `ilo run --strict --sandbox --max-steps 200000`
          AND passes all hidden/shadow assertions under `--cross-engine`
    +0.2  brevity bonus scaled inversely by emitted `.@` tokens, STRICTLY gated behind
          both clean `--strict` (0 warnings) AND 100% pass (cannot reward-hack broken code)

CLI usage:
  python3 bench/rl_eval.py --ilo-bin ./target/release/ilo --code-file prog.@ --expected "42"
  python3 bench/rl_eval.py --ilo-bin ./target/release/ilo --jsonl rollouts.jsonl --out scores.json
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any

try:
    import tiktoken
    _ENC = tiktoken.get_encoding("cl100k_base")
    def count_tokens(s: str) -> int:
        return len(_ENC.encode(s or ""))
except Exception:
    def count_tokens(s: str) -> int:
        return max(len(s) // 4, len(s.split()))


def score_candidate(
    ilo_bin: str,
    code: str,
    expected_stdout: str | None = None,
    hidden_tests_block: str = "",
    max_steps: int = 200_000,
    cross_engine: bool = True,
    ro_dir: str | None = None,
    timeout_s: float = 8.0,
) -> dict[str, Any]:
    """Deterministically verify, execute, and score a single `.@` candidate."""
    t0 = time.perf_counter()
    emitted_tokens = count_tokens(code)
    full_source = code.rstrip() + ("\n\n" + hidden_tests_block.strip() if hidden_tests_block.strip() else "") + "\n"

    with tempfile.NamedTemporaryFile("w", suffix=".@", delete=False) as f:
        f.write(full_source)
        path = f.name

    try:
        # Stage 1: `ilo check --strict --sandbox [--cross-engine] --json`
        chk_args = [
            ilo_bin,
            "check",
            "--strict",
            "--sandbox",
            "--max-steps",
            str(max_steps),
            "--json",
        ]
        if cross_engine:
            chk_args.append("--cross-engine")
        if ro_dir:
            chk_args.append(f"--ro-dir={ro_dir}")
        chk_args.append(path)

        chk = subprocess.run(chk_args, capture_output=True, text=True, timeout=timeout_s)
        raw_diag = (chk.stdout + "\n" + chk.stderr).strip()
        errors, warnings = [], []
        for ln in raw_diag.splitlines():
            ln = ln.strip()
            if not ln:
                continue
            try:
                obj = json.loads(ln)
                if obj.get("kind") == "contract_obligations":
                    continue
                sev = obj.get("severity", "")
                if sev == "error":
                    errors.append(obj)
                elif sev == "warning":
                    warnings.append(obj)
            except Exception:
                pass

        strict_clean = (chk.returncode == 0) and (len(errors) == 0) and (len(warnings) == 0)

        if not strict_clean:
            return {
                "reward": 0.0,
                "strict_clean": False,
                "tests_passed": False,
                "cross_engine": cross_engine,
                "error_count": len(errors),
                "warning_count": len(warnings),
                "emitted_tokens": emitted_tokens,
                "stage": "ilo_check_strict",
                "stderr_preview": raw_diag[:500],
                "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }

        reward = 1.0  # Clean --strict (0 errors, 0 warnings/hints, shadow tests passed)

        # Stage 2: Execute under fail-closed sandbox and check exact expected_stdout (if supplied)
        tests_passed = True
        got_stdout = ""
        stage = "pass"
        run_err = ""

        if expected_stdout is not None:
            run_args = [
                ilo_bin,
                "run",
                "--strict",
                "--sandbox",
                "--max-steps",
                str(max_steps),
                "--no-hints",
            ]
            if ro_dir:
                run_args.append(f"--ro-dir={ro_dir}")
            run_args.append(path)

            run = subprocess.run(run_args, capture_output=True, text=True, timeout=timeout_s)
            got_stdout = run.stdout.strip()
            if run.returncode != 0:
                tests_passed = False
                stage = "ilo_run_err"
                run_err = (run.stderr or run.stdout).strip()[:400]
            elif got_stdout != expected_stdout.strip():
                tests_passed = False
                stage = "wrong_output"
                run_err = f"expected={expected_stdout.strip()!r} got={got_stdout!r}"[:400]

        if tests_passed:
            reward += 2.0
            # Gated brevity bonus (+0.0 .. +0.2): ONLY awarded when strict_clean AND tests_passed
            brevity = 0.2 * min(1.0, 40.0 / max(float(emitted_tokens), 40.0))
            reward = round(reward + brevity, 4)

        return {
            "reward": reward,
            "strict_clean": True,
            "tests_passed": tests_passed,
            "cross_engine": cross_engine,
            "error_count": 0,
            "warning_count": 0,
            "emitted_tokens": emitted_tokens,
            "stage": stage,
            "stderr_preview": run_err,
            "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }
    except subprocess.TimeoutExpired:
        return {
            "reward": 0.0,
            "strict_clean": False,
            "tests_passed": False,
            "cross_engine": cross_engine,
            "error_count": 1,
            "warning_count": 0,
            "emitted_tokens": emitted_tokens,
            "stage": "timeout",
            "stderr_preview": f"timed out after {timeout_s}s",
            "wall_ms": round((time.perf_counter() - t0) * 1000.0, 2),
        }
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass


def main() -> None:
    ap = argparse.ArgumentParser(description="ilo 2.0 deterministic RLVR reward evaluator (ilo rl-eval)")
    ap.add_argument("--ilo-bin", default=str(Path(__file__).resolve().parent.parent / "target/release/ilo"))
    ap.add_argument("--code-file", help="Single .@ source file to score")
    ap.add_argument("--expected", default=None, help="Expected stdout for single file")
    ap.add_argument("--no-cross-engine", action="store_true")
    ap.add_argument("--jsonl", help="Batch JSONL of {id, code, expected_output, hidden_tests?}")
    ap.add_argument("--out", help="Optional JSON output path for batch mode")
    args = ap.parse_args()

    if args.code_file:
        code = Path(args.code_file).read_text()
        res = score_candidate(
            args.ilo_bin,
            code,
            expected_stdout=args.expected,
            cross_engine=not args.no_cross_engine,
        )
        print(json.dumps(res, indent=2))
        raise SystemExit(0 if res["strict_clean"] and res["tests_passed"] else 1)

    if args.jsonl:
        rows = []
        for line in Path(args.jsonl).read_text().splitlines():
            if not line.strip():
                continue
            item = json.loads(line)
            s = score_candidate(
                args.ilo_bin,
                item["code"],
                expected_stdout=item.get("expected_output"),
                hidden_tests_block=item.get("hidden_tests", ""),
                cross_engine=not args.no_cross_engine,
            )
            rows.append({"id": item.get("id", ""), **s})
        summary = {
            "count": len(rows),
            "strict_clean": sum(1 for r in rows if r["strict_clean"]),
            "tests_passed": sum(1 for r in rows if r["tests_passed"]),
            "mean_reward": round(sum(r["reward"] for r in rows) / max(len(rows), 1), 4),
            "rows": rows,
        }
        if args.out:
            Path(args.out).write_text(json.dumps(summary, indent=2) + "\n")
        print(json.dumps({k: v for k, v in summary.items() if k != "rows"}, indent=2))
        return

    ap.error("specify --code-file or --jsonl")


if __name__ == "__main__":
    main()
