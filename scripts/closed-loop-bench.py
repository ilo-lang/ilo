#!/usr/bin/env python3
"""
Closed-loop benchmark: ilo vs alternative language CLI (Phase 5, ILO-364).

Drives a full LLM → compile → repair → retry loop for each task on each
language (ilo and optionally a second CLI such as Zero), across both Haiku
and Sonnet model families.  Measures the per-task total cost in tokens and
wall-clock time.

Per task, per language, per model this script logs:
  - generation_tokens     total tokens generated across all attempts
  - thinking_tokens       how much of generation_tokens the provider billed as
                          model reasoning. A summing metric, so it is a LOWER
                          BOUND whenever thinking_unknown_attempts > 0.
  - thinking_unknown_attempts  attempts whose backend did not report a thinking
                          split (None is not zero — see call_llm)
  - code_tokens           generation_tokens - thinking_tokens, or null when any
                          attempt failed to report a split (then the difference
                          would silently fold reasoning into "code")
  - repair_tokens_by_turn tokens generated in each repair attempt (list)
  - input_tokens          total input/context tokens across all attempts
  - attempts_to_success   how many attempts were needed (None if failed)
  - success_rate          1.0 / 0.0 per run (across retry_cap attempts)
  - wall_time_s           total wall-clock seconds for this task
  - final_outcome         "working" | "partial" | "failed"
  - attempt_trace         per-attempt record: generated code, rc, stdout,
                          stderr, error_detail. Without this a failed run is
                          an unattributable token count (ILO-518).

Output
  bench/closed-loop-<stamp>.json  structured JSON dataset
  bench/closed-loop-<stamp>.md    markdown writeup with headline table
  where <stamp> is YYYY-MM-DD-HHMMSS (UTC), so repeat runs on the same day
  do not overwrite each other.

Usage
  # ilo only, both models
  python3 scripts/closed-loop-bench.py

  # specify an ilo binary (default: ilo from PATH)
  python3 scripts/closed-loop-bench.py --ilo ./target/release/ilo

  # also benchmark a second language CLI
  python3 scripts/closed-loop-bench.py --lang2-name zero --lang2-bin zero --lang2-ext .zero

  # single task dry-run (no LLM calls — just print task spec)
  python3 scripts/closed-loop-bench.py --dry-run

  # single task
  python3 scripts/closed-loop-bench.py --task simple-function

  # single model
  python3 scripts/closed-loop-bench.py --model haiku

Environment
  ANTHROPIC_API_KEY   required

Retry cap
  Default N=5.  Override with --retry-cap N.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

REPO_ROOT = Path(__file__).resolve().parent.parent
BENCH_DIR = REPO_ROOT / "bench"
TASKS_FILE = BENCH_DIR / "closed-loop" / "tasks.json"
SKILLS_DIR = REPO_ROOT / "skills" / "ilo"

DEFAULT_RETRY_CAP = 5
ILO_TIMEOUT = 20  # seconds per ilo run
LANG2_TIMEOUT = 20  # seconds per secondary language run
# Per-generation wall clock for whichever provider serves the turn (CLI, direct
# API, or ollama). This was hardcoded to 120s, which truncated long generations
# on the heavy tasks (pipeline-report generates ~17k tokens) and then burned a
# retry slot on a latency artefact rather than a language failure — two recorded
# cells lost a turn that way, converting harness slowness into a scored
# "failed". Override per run with ILO_BENCH_GEN_TIMEOUT.
GEN_TIMEOUT = int(os.environ.get("ILO_BENCH_GEN_TIMEOUT", "900"))

MODELS = {
    "haiku": "claude-haiku-4-5",
    "sonnet": "claude-sonnet-4-5",
}

# CLI provider: reverse-map model_id to the claude CLI's model alias.
CLI_ALIAS = {"claude-haiku-4-5": "haiku", "claude-sonnet-4-5": "sonnet"}
CLAUDE_BIN = os.path.expanduser("~/.local/bin/claude")
# Generation backend: "cli", "api", or "ollama". The effective default is "cli"
# (plan subscription) — argparse carries the same default and env override, and
# main() assigns over this value. Kept in sync so importing this module can
# never silently route metered API calls.
PROVIDER = os.environ.get("ILO_BENCH_PROVIDER", "cli")
OLLAMA_MODEL = os.environ.get("ILO_BENCH_MODEL", "glm-5.2:cloud")

# Refreshed by call_llm on every turn: which model actually served it, taken
# from the provider's own response (CLI: the `modelUsage` keys plus each
# entry's canonicalModel/provider). Lets a result record provenance instead of
# trusting the alias it asked for.
LAST_SERVED: dict[str, list[str]] = {}

# Outcome ranks for partial ordering
OUTCOME_RANK = {"working": 2, "partial": 1, "failed": 0}

# ---------------------------------------------------------------------------
# ILO skill context (cached once per process to match steady-state economics)
# ---------------------------------------------------------------------------

_SKILL_CACHE: dict[str, str] = {}


def load_skill_text(module_name: str, ilo_bin: str) -> str:
    """Load skill module, caching in memory (steady-state: single load)."""
    if module_name in _SKILL_CACHE:
        return _SKILL_CACHE[module_name]
    try:
        result = subprocess.run(
            [ilo_bin, "skill", "get", module_name],
            capture_output=True, text=True, timeout=10,
        )
        if result.returncode == 0 and result.stdout.strip():
            _SKILL_CACHE[module_name] = result.stdout
            return result.stdout
    except (FileNotFoundError, subprocess.TimeoutExpired):
        pass
    path = SKILLS_DIR / f"{module_name}.md"
    if path.exists():
        text = path.read_text()
        _SKILL_CACHE[module_name] = text
        return text
    fallback = f"# {module_name}\n(skill module not found)\n"
    _SKILL_CACHE[module_name] = fallback
    return fallback


# Core modules loaded when a task declares no explicit `modules` list.
DEFAULT_MODS = ["ilo-language", "ilo-builtins-core", "ilo-builtins-text",
                "ilo-builtins-math", "ilo-builtins-io"]
# Always-loaded so the repair loop is spec-armed: the model sees how to read
# ILO-XXXX diagnostics and the edit-loop contract on every retry.
REPAIR_MODS = ["ilo-errors", "ilo-edit-loop"]


# Progressive disclosure: compact spec first, modules on repair
COMPACT_SPEC_PATH = REPO_ROOT.parent / "ilo" / "compact-spec.md"

def ilo_context_compact() -> str:
    """960-token bootstrap spec for first attempt."""
    if COMPACT_SPEC_PATH.exists():
        return COMPACT_SPEC_PATH.read_text()
    return ""

# Map error patterns to the module that would help fix them
MODULE_FOR_ERROR = {
    "parse": "ilo-language",
    "arity": "ilo-builtins-core",
    "undefined": "ilo-builtins-core",
    "type": "ilo-language",
    "reserved": "ilo-language",
    "effect": "ilo-language",
    "io": "ilo-builtins-io",
    "env": "ilo-builtins-io",
    "file": "ilo-builtins-io",
    "http": "ilo-builtins-io",
    "json": "ilo-builtins-io",
    "math": "ilo-builtins-math",
    "round": "ilo-builtins-math",
    "string": "ilo-builtins-text",
    "text": "ilo-builtins-text",
    "regex": "ilo-builtins-text",
    "fmt": "ilo-builtins-text",
    "result": "ilo-language",
}

def ilo_context_for_repair(error_text: str, ilo_bin: str) -> str:
    """Compact spec + the one module most relevant to the error."""
    base = ilo_context_compact()
    # Find which module to add based on error content
    error_lower = error_text.lower()
    module_to_add = None
    for pattern, module in MODULE_FOR_ERROR.items():
        if pattern in error_lower:
            module_to_add = module
            break
    if module_to_add:
        extra = load_skill_text(module_to_add, ilo_bin)
        return base + "\n\n--- " + module_to_add.upper() + " ---\n" + extra
    return base

def ilo_context(ilo_bin: str, task_modules: list[str] | None = None) -> str:
    """Return the ilo spec for first attempt (compact only)."""
    return ilo_context_compact()


# ---------------------------------------------------------------------------
# Prompts
# ---------------------------------------------------------------------------

ILO_SYSTEM = """\
You are an ilo programming language expert. Given a task description and the
relevant ilo skill documentation, write a complete, runnable ilo program that
solves the task.

Rules:
- Semicolons separate statements WITHIN a fn body only. Each top-level
  statement or fn declaration goes on its OWN unindented line: a statement
  glued after a fn header with ';' becomes part of that fn's body and loses
  access to top-level bindings.
- Use brace-lambdas {x> body} for HOF args: map {x> *x x} xs
- SPACE REQUIRED after > in brace lambdas: {x> >x 10} NOT {x>>x 10}
- For sum of a list, use sum xs (not fld).
- Keep under 50 lines.
- If the task requires network or environment access not available offline,
  mock it with a literal value.
- Output ONLY the ilo program, no explanation, no markdown fences.
"""

LANG2_SYSTEM = """\
You are a programming language expert. Write a complete, runnable program in
{lang_name} that solves the task described below.

Rules:
- The program must be a single self-contained file.
- Print the result(s) to stdout. The expected output is provided; your program
  must print exactly that output when run.
- Keep the program under 50 lines.
- If the task requires network or environment access not available offline,
  mock it with a literal value.
- Output ONLY the program source, no explanation, no markdown fences.
"""


def make_initial_prompt(task: dict[str, Any], context: str, lang: str) -> str:
    return (
        f"Task: {task['description']}\n\n"
        f"Expected output: {task['expected_output']}\n\n"
        f"---LANGUAGE DOCUMENTATION---\n{context}\n---END---\n"
    )


def make_repair_prompt(
    task: dict[str, Any],
    context: str,
    error: str,
    lang: str,
    prior_attempts: list[tuple[str, str]] | None = None,
    code: str = "",
    ilo_bin: str = "ilo",
) -> str:
    prompt = (
        f"The previous {lang} program for this task failed.\n"
        f"Task: {task['description']}\n"
        f"Error / actual output:\n{error}\n\n"
    )

    # ILO-543: if this is ilo, run ilo check --json to get structured fix_plans.
    # The fix_plan gives exact before->after edits the model can apply directly,
    # instead of interpreting error prose.
    if lang == "ilo" and code:
        import json as _json, subprocess as _sp, tempfile as _tf, os as _os
        try:
            with _tf.NamedTemporaryFile(suffix=".@", mode="w", delete=False) as f:
                f.write(code)
                fp = f.name
            r = _sp.run([ilo_bin, "check", "--json", fp], capture_output=True, text=True, timeout=10)
            _os.unlink(fp)
            fixes = []
            for line in r.stdout.strip().split("\n"):
                line = line.strip()
                if not line:
                    continue
                try:
                    d = _json.loads(line)
                    plan = d.get("fix_plan")
                    if plan and plan.get("edits"):
                        for e in plan["edits"]:
                            fixes.append(f"  Line {e['line_start']}: replace `{e['before']}` with `{e['after']}`")
                except _json.JSONDecodeError:
                    pass
            if fixes:
                prompt += "APPLY THESE FIXES (structured fix_plan from ilo check):\n"
                prompt += "\n".join(fixes) + "\n\n"
        except Exception:
            pass  # fix_plan extraction is best-effort

    # ILO-P011 reserved-name detection: extract the offending name and
    # suggest a concrete rename. The model repeatedly ignores the generic
    # "rename to something like" hint, so we make it explicit.
    import re as _re
    p011_matches = _re.findall(r"`(\w+)` is a builtin and cannot be used as a binding", error)
    if p011_matches:
        prompt += "CRITICAL: The following variable names are RESERVED builtins in ilo. You MUST rename them:\n"
        for name in p011_matches:
            # Suggest a 4+ char alternative
            alt = name[:2] + "v" if len(name) > 2 else name + "v"
            prompt += f"  `{name}` -> use `{alt}` or `{name}ue` or any 4+ char name instead\n"
        prompt += "\n"

    # Include prior attempt history so the model doesn't repeat the same fix
    # that already failed (ILO-530).
    if prior_attempts:
        prompt += "Prior attempts that also failed (DO NOT repeat these):\n"
        for i, (prev_code, prev_err) in enumerate(prior_attempts, 1):
            # Truncate to keep prompt small; the agent doesn't need full code,
            # just enough to recognise what was tried
            code_preview = prev_code[:200] + ("..." if len(prev_code) > 200 else "")
            err_preview = prev_err[:150] + ("..." if len(prev_err) > 150 else "")
            prompt += f"  Attempt {i}: {err_preview}\n"
            prompt += f"    tried: {code_preview}\n"
        prompt += "\n"
    # Each generation is an independent, stateless CLI call: without the failing
    # program in the prompt the model rewrites blind from the error text alone,
    # which is resampling, not repair.
    if code:
        prompt += f"The program that failed:\n---BEGIN {lang}---\n{code}\n---END---\n\n"
    prompt += (
        f"Rewrite the program to fix the error. Output ONLY the {lang} code.\n"
        f"---LANGUAGE DOCUMENTATION---\n{context}\n---END---\n"
    )
    return prompt


# ---------------------------------------------------------------------------
# API call
# ---------------------------------------------------------------------------

def _strip_fences(text: str) -> str:
    """Strip markdown code fences (```lang ... ```) from model output."""
    stripped = text.strip()
    if stripped.startswith("```"):
        lines = stripped.split("\n")
        start = 1
        end = len(lines) - 1 if lines[-1].strip() == "```" else len(lines)
        return "\n".join(lines[start:end])
    return text


def call_llm(
    system: str,
    user: str,
    model_id: str,
    api_key: str,
) -> tuple[str, int, int, int | None]:
    """Returns (text, output_tokens, input_tokens, thinking_tokens).  Raises on error.

    `thinking_tokens` is how much of `output_tokens` the provider billed as
    reasoning. It is `None` when the backend does not report the split — and
    `None` is not zero: unreported is unknown, not empty (ILO-364 §22).

    Side effect: refreshes `LAST_SERVED` with the model that actually served the
    turn, so callers can record provenance rather than the requested alias.
    """
    LAST_SERVED.clear()
    if PROVIDER == "cli":
        return call_llm_cli(system, user, model_id)
    if PROVIDER == "ollama":
        return call_llm_ollama(system, user)
    import urllib.request

    payload = json.dumps({
        "model": model_id,
        "max_tokens": 1024,
        "system": system,
        "messages": [{"role": "user", "content": user}],
    }).encode()

    req = urllib.request.Request(
        "https://api.anthropic.com/v1/messages",
        data=payload,
        headers={
            "x-api-key": api_key,
            "anthropic-version": "2023-06-01",
            "content-type": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=GEN_TIMEOUT) as resp:
        body = json.loads(resp.read())

    text = body["content"][0]["text"]
    text = _strip_fences(text)
    output_tokens = body["usage"]["output_tokens"]
    input_tokens = body["usage"]["input_tokens"]
    LAST_SERVED.update({"served": [body.get("model", model_id)]})
    # The Messages API does not break output_tokens down by kind.
    return text, output_tokens, input_tokens, None


def call_llm_ollama(system: str, user: str) -> tuple[str, int, int, None]:
    """Call via ollama (local or cloud). Returns (text, output_tokens, input_tokens, None).

    ollama exposes no thinking/code split, so the fourth slot is always `None`
    (unknown) rather than 0 (no reasoning).
    """
    import urllib.request
    payload = json.dumps({
        "model": OLLAMA_MODEL,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        "stream": False,
        "options": {"num_predict": 1024},
    }).encode()
    req = urllib.request.Request("http://localhost:11434/api/chat", data=payload,
                                 headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=GEN_TIMEOUT) as resp:
        d = json.loads(resp.read())
    text = d.get("message", {}).get("content", "")
    text = _strip_fences(text)
    out_tok = d.get("eval_count", 0)
    in_tok = d.get("prompt_eval_count", 0)
    LAST_SERVED.update({"served": [d.get("model", OLLAMA_MODEL)]})
    return text, out_tok, in_tok, None

def call_llm_cli(system: str, user: str, model_id: str) -> tuple[str, int, int, int | None]:
    """Call via claude CLI (plan subscription). Returns (text, output_tokens, input_tokens, thinking_tokens).

    The CLI folds reasoning into `output_tokens`; its `usage.output_tokens_details`
    separates it back out. This is the only backend wired here that can, and it is
    the reason generation_tokens changed meaning without its name changing (§22).

    Uses --allowedTools '' (no tools, pure generation) and --append-system-prompt
    for the ilo-expert persona. Note: the CLI loads ~150K tokens of its own agent
    context (cache_read on warm sessions); input_tokens includes this baseline.
    """
    import subprocess
    alias = CLI_ALIAS.get(model_id, "haiku")
    cmd = [
        CLAUDE_BIN, "-p",
        "--dangerously-skip-permissions",
        "--model", alias,
        "--allowedTools", "",
        "--append-system-prompt", system,
        "--output-format", "json",
    ]
    proc = subprocess.run(cmd, input=user, capture_output=True, text=True, timeout=GEN_TIMEOUT)
    try:
        d = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise RuntimeError(f"CLI returned non-JSON: {proc.stdout[:200]}") from exc
    if d.get("is_error"):
        raise RuntimeError(f"CLI error: {d.get('api_error_status', proc.stderr[:200])}")
    text = d.get("result", "")
    # strip markdown fences if present (CLI sometimes wraps)
    if text.startswith("```"):
        lines = text.split("\n")
        text = "\n".join(lines[1:-1] if lines[-1].strip() == "```" else lines[1:])
    # Provenance from the response itself: `modelUsage` is keyed by the model
    # that actually served the turn, and each entry names its canonical model
    # and provider. A silently rerouted alias is invisible in token counts, so
    # record it here rather than trusting the alias we asked for.
    mu = d.get("modelUsage") or {}
    LAST_SERVED.update({
        "served": sorted(mu),
        "canonical": sorted({v.get("canonicalModel") for v in mu.values() if v.get("canonicalModel")}),
        "provider": sorted({v.get("provider") for v in mu.values() if v.get("provider")}),
    })
    u = d.get("usage", {})
    # Present-but-zero (0 means "this turn emitted no reasoning") is a real
    # measurement and stays 0; only an absent key is unknown (None).
    thinking = (u.get("output_tokens_details") or {}).get("thinking_tokens")
    return text, u.get("output_tokens", 0), u.get("input_tokens", 0), thinking


# ---------------------------------------------------------------------------
# Run helpers
# ---------------------------------------------------------------------------

def run_ilo(code: str, ilo_bin: str) -> tuple[str, str, int]:
    """Write code to a temp .ilo file, run it, return (stdout, stderr, rc)."""
    # `.@` is canonical. `.ilo` emits a deprecation hint on *every* run, which
    # lands in stderr and therefore in every repair prompt — pure distractor
    # tokens the model has to read past on each retry (ILO-518).
    with tempfile.NamedTemporaryFile(suffix=".@", mode="w", delete=False) as f:
        f.write(code)
        tmp = f.name
    try:
        r = subprocess.run(
            [ilo_bin, tmp, "main"],
            capture_output=True, text=True, timeout=ILO_TIMEOUT,
        )
        return r.stdout, r.stderr, r.returncode
    except subprocess.TimeoutExpired:
        return "", "timeout", 1
    finally:
        os.unlink(tmp)


def run_lang2(code: str, lang2_bin: str, ext: str) -> tuple[str, str, int]:
    """Write code to a temp file with given ext, run via lang2_bin, return (stdout, stderr, rc)."""
    with tempfile.NamedTemporaryFile(suffix=ext, mode="w", delete=False) as f:
        f.write(code)
        tmp = f.name
    try:
        r = subprocess.run(
            [lang2_bin, tmp],
            capture_output=True, text=True, timeout=LANG2_TIMEOUT,
        )
        return r.stdout, r.stderr, r.returncode
    except subprocess.TimeoutExpired:
        return "", "timeout", 1
    finally:
        os.unlink(tmp)


def classify_outcome(expected: str, stdout: str, stderr: str, rc: int) -> str:
    if rc != 0:
        return "failed"
    # Normalise: strip whitespace, unescape \n in expected
    expected_norm = expected.replace("\\n", "\n").strip()
    actual_norm = stdout.strip()
    if actual_norm == expected_norm:
        return "working"
    return "partial"


# ---------------------------------------------------------------------------
# Core: run one task for one language on one model
# ---------------------------------------------------------------------------

def run_task(
    task: dict[str, Any],
    lang: str,                # "ilo" or lang2_name
    model_key: str,           # "haiku" | "sonnet"
    model_id: str,
    api_key: str,
    retry_cap: int,
    ilo_bin: str,
    lang2_bin: str | None,
    lang2_ext: str,
) -> dict[str, Any]:
    model_id_used = model_id
    is_ilo = (lang == "ilo")

    # Build context
    if is_ilo:
        context = ilo_context(ilo_bin, task.get("modules"))
        system = ILO_SYSTEM
        run_fn = lambda code: run_ilo(code, ilo_bin)  # noqa: E731
    else:
        context = f"(No formal language documentation available for {lang}.)"
        system = LANG2_SYSTEM.format(lang_name=lang)
        run_fn = lambda code: run_lang2(code, lang2_bin, lang2_ext)  # noqa: E731

    user = make_initial_prompt(task, context, lang)

    total_gen_tokens = 0
    total_input_tokens = 0
    total_thinking_tokens = 0
    thinking_unknown_attempts = 0
    repair_tokens_by_turn: list[int] = []
    prior_errors: list[tuple[str, str]] = []  # (code, error) for ILO-530 memory
    attempts = 0
    outcome = "failed"
    # Per-attempt forensic trail. Without this a failed run is an unattributable
    # token count: you cannot tell a harness/entry-point artefact from genuine
    # language friction after the fact (ILO-518).
    attempt_trace: list[dict[str, Any]] = []
    # Models that actually served this cell's turns (refreshed per call by
    # call_llm). Rolled into the result so the `model` column is verified.
    served_seen: set[str] = set()
    wall_start = time.monotonic()

    for attempt in range(1, retry_cap + 1):
        attempts = attempt
        try:
            code, gen_tok, inp_tok, think_tok = call_llm(system, user, model_id, api_key)
            served_seen.update(LAST_SERVED.get("served") or [])
        except Exception as exc:  # noqa: BLE001
            print(f"      [attempt {attempt}] API error: {exc}", file=sys.stderr)
            attempt_trace.append({
                "attempt": attempt,
                "api_error": str(exc)[:500],
            })
            time.sleep(2)
            continue

        total_gen_tokens += gen_tok
        total_input_tokens += inp_tok
        if think_tok is None:
            thinking_unknown_attempts += 1
        else:
            total_thinking_tokens += think_tok
        if attempt == 1:
            pass  # first attempt is not a repair
        else:
            repair_tokens_by_turn.append(gen_tok)

        stdout, stderr, rc = run_fn(code)
        outcome = classify_outcome(task["expected_output"], stdout, stderr, rc)

        print(
            f"      attempt={attempt} outcome={outcome} "
            f"gen_tok={gen_tok} think_tok={think_tok} rc={rc}",
            file=sys.stderr,
        )

        error_detail = (stderr or stdout or "(no output)").strip()[:1000]
        if outcome != "working":
            prior_errors.append((code, error_detail))
        attempt_trace.append({
            "attempt": attempt,
            "outcome": outcome,
            "generation_tokens": gen_tok,
            "thinking_tokens": think_tok,
            "input_tokens": inp_tok,
            "rc": rc,
            "code": code,
            "stdout": stdout.strip()[:1000],
            "stderr": stderr.strip()[:1000],
            "error_detail": error_detail if outcome != "working" else None,
            "served": sorted(LAST_SERVED.get("served") or []),
        })

        if outcome == "working":
            break

        # Build the repair prompt. Progressive disclosure: the first attempt
        # gets the compact spec, a repair turn additionally gets the one module
        # covering the diagnostic it just hit.
        if lang == "ilo":
            repair_context = ilo_context_for_repair(error_detail, ilo_bin)
        else:
            repair_context = context
        user = make_repair_prompt(task, repair_context, error_detail, lang, prior_attempts=prior_errors, code=code, ilo_bin=ilo_bin)

    wall_time = time.monotonic() - wall_start
    attempts_to_success = attempts if outcome == "working" else None

    return {
        "task": task["id"],
        "language": lang,
        "model": model_key,
        "model_id": model_id_used,
        "generation_tokens": total_gen_tokens,
        "thinking_tokens": total_thinking_tokens,
        "thinking_unknown_attempts": thinking_unknown_attempts,
        # Only meaningful when every attempt reported a split; otherwise the
        # subtraction would attribute unknown reasoning to the program text.
        "code_tokens": (total_gen_tokens - total_thinking_tokens
                        if thinking_unknown_attempts == 0 else None),
        "input_tokens": total_input_tokens,
        "repair_tokens_by_turn": repair_tokens_by_turn,
        "attempts_to_success": attempts_to_success,
        "attempts_total": attempts,
        "success_rate": 1.0 if outcome == "working" else 0.0,
        "wall_time_s": round(wall_time, 2),
        "final_outcome": outcome,
        "served_models": sorted(served_seen),
        "attempt_trace": attempt_trace,
    }


# ---------------------------------------------------------------------------
# Output helpers
# ---------------------------------------------------------------------------

def write_json(results: list[dict[str, Any]], date_str: str) -> Path:
    out = BENCH_DIR / f"closed-loop-{date_str}.json"
    payload = {
        "generated": datetime.now(timezone.utc).isoformat(),
        "harness": "closed-loop-bench.py",
        "ticket": "ILO-364",
        "results": results,
    }
    out.write_text(json.dumps(payload, indent=2))
    return out


def write_markdown(results: list[dict[str, Any]], date_str: str) -> Path:
    out = BENCH_DIR / f"closed-loop-{date_str}.md"

    # Index results: (task, lang, model) -> record
    idx: dict[tuple[str, str, str], dict] = {}
    tasks_seen: list[str] = []
    langs_seen: list[str] = []
    models_seen: list[str] = []
    for r in results:
        key = (r["task"], r["language"], r["model"])
        idx[key] = r
        if r["task"] not in tasks_seen:
            tasks_seen.append(r["task"])
        if r["language"] not in langs_seen:
            langs_seen.append(r["language"])
        if r["model"] not in models_seen:
            models_seen.append(r["model"])

    lines: list[str] = [
        f"# Closed-loop benchmark: ilo vs Zero per-task economics",
        f"",
        f"Generated: {datetime.now(timezone.utc).strftime('%Y-%m-%d %H:%M UTC')}  ",
        f"Ticket: [ILO-364](https://linear.app/ilo-lang/issue/ILO-364)  ",
        f"Retry cap: {DEFAULT_RETRY_CAP}",
        f"",
        f"## Summary",
        f"",
        f"This table shows per-task economics across languages and models.",
        f"Columns: total generation tokens (gen), of which model reasoning (think; `>=` marks a lower bound), input tokens (inp), attempts to success (att), wall time (s), outcome.",
        f"",
    ]

    # Provenance: the `model` column above is the *requested* alias. Print what
    # the provider's own response said actually served each turn, so a bench run
    # can never be quoted for a model that did not generate it.
    served_all = sorted({m for r in results for m in r.get("served_models", [])})
    if served_all:
        lines.append(f"Models served (per provider response): {', '.join(served_all)}  ")
    # Infra losses are a harness artefact, not a language failure: the retry cap
    # is consumed by a timeout/API error, so the cell is scored on fewer model
    # turns than every other cell. Name them rather than letting them hide.
    infra_losses = [
        (r["task"], r["model"], a["attempt"], str(a.get("api_error", ""))[:60])
        for r in results
        for a in r.get("attempt_trace", [])
        if "api_error" in a
    ]
    if infra_losses:
        lines.append(
            f"Infrastructure losses (generation error ate a retry slot; "
            f"{len(infra_losses)} attempt(s), cells need a re-run):  "
        )
        for task, model, attempt, why in infra_losses:
            lines.append(f"- `{task}`/{model} attempt {attempt}: {why}  ")
    lines.append("")

    # Build header for each lang+model combo
    combos = [(lang, model) for lang in langs_seen for model in models_seen]

    lines.append("| task | " + " | ".join(
        f"{lang}/{model}: gen | think | inp | att | time | outcome"
        for lang, model in combos
    ) + " |")
    lines.append("|---" * (1 + len(combos) * 6) + "|")

    for task in tasks_seen:
        row = f"| {task} |"
        for lang, model in combos:
            r = idx.get((task, lang, model))
            if r:
                att = str(r["attempts_to_success"]) if r["attempts_to_success"] else "-"
                # ">=N" when some attempt's backend reported no split: the sum is
                # a floor, and a bare N would read as a complete measurement.
                think = (f"{r['thinking_tokens']}"
                         if not r["thinking_unknown_attempts"]
                         else f">={r['thinking_tokens']}")
                row += (
                    f" {r['generation_tokens']} |"
                    f" {think} |"
                    f" {r['input_tokens']} |"
                    f" {att} |"
                    f" {r['wall_time_s']}s |"
                    f" {r['final_outcome']} |"
                )
            else:
                row += " - | - | - | - | - | - |"
        lines.append(row)

    lines += [
        f"",
        f"## Per-task details",
        f"",
    ]

    for task in tasks_seen:
        lines.append(f"### {task}")
        for lang in langs_seen:
            for model in models_seen:
                r = idx.get((task, lang, model))
                if not r:
                    continue
                lines += [
                    f"",
                    f"**{lang} / {model}**  ",
                    f"- Generation tokens: {r['generation_tokens']}  ",
                    f"- Thinking tokens (deliberation): {r['thinking_tokens']}  "
                    + ("" if not r["thinking_unknown_attempts"]
                       else f"— LOWER BOUND, {r['thinking_unknown_attempts']} attempt(s) unreported  "),
                    f"- Code tokens (generation − thinking): {r['code_tokens']}  ",
                    f"- Input tokens (context): {r['input_tokens']}  ",
                    f"- Attempts total: {r['attempts_total']}  ",
                    f"- Attempts to success: {r['attempts_to_success']}  ",
                    f"- Repair tokens by turn: {r['repair_tokens_by_turn']}  ",
                    f"- Wall time: {r['wall_time_s']}s  ",
                    f"- Outcome: **{r['final_outcome']}**  ",
                ]
        lines.append("")

    lines += [
        f"## Notes",
        f"",
        f"- Zero language CLI was not available in this environment; Zero column deferred.",
        f"  To add Zero, run: `python3 scripts/closed-loop-bench.py --lang2-name zero --lang2-bin <path-to-zero> --lang2-ext .zero`",
        f"- `generation_tokens` is the provider's `output_tokens` and includes model",
        f"  thinking. `thinking_tokens` splits out the part the CLI reports as reasoning",
        f"  (`usage.output_tokens_details.thinking_tokens`); `code_tokens` is the remainder",
        f"  and is null unless every attempt reported a split. Only the cli provider",
        f"  reports it — api and ollama rows carry `thinking_unknown_attempts`.",
        f"- Token totals are NOT comparable across runs recorded before this split: the",
        f"  metric changed meaning when the served models began emitting thinking by",
        f"  default. Compare pass/fail, not tokens.",
        f"- Skill documentation is loaded once per process (steady-state caching).",
        f"- One-shot economics (first attempt only) can be derived from `repair_tokens_by_turn` in the JSON.",
        f"- Re-run at any time; output files are timestamped (date + HHMMSS), so repeat runs on the same day never overwrite each other.",
        f"",
        f"## Deferred",
        f"",
        f"- Zero CLI integration (ILO-364 Phase 5.b): blocked on Zero being installable in CI.",
        f"- Pre/post [ILO-360](https://linear.app/ilo-lang/issue/ILO-360) comparison: run baseline now, re-run after typed fix plans land.",
        f"- Empirical retry-cap tuning: first run curves are in `repair_tokens_by_turn`; "
        f"adjust `--retry-cap` once flattening point is visible.",
    ]

    out.write_text("\n".join(lines) + "\n")
    return out


# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ilo", default=os.environ.get("ILO", "ilo"),
                        help="Path to ilo binary.")
    parser.add_argument("--retry-cap", type=int, default=DEFAULT_RETRY_CAP,
                        help="Max repair attempts per task (default 5).")
    parser.add_argument("--model", choices=["haiku", "sonnet", "both"],
                        default="both", help="Model(s) to run.")
    parser.add_argument("--provider", choices=["cli", "api", "ollama"],
                        default=os.environ.get("ILO_BENCH_PROVIDER", "cli"),
                        help="Generation backend: cli (claude CLI on plan, default) or api (direct Anthropic API, metered).")
    parser.add_argument("--task", metavar="ID",
                        help="Run only this task ID.")
    parser.add_argument("--lang2-name", default=None,
                        help="Name of second language to benchmark (e.g. zero).")
    parser.add_argument("--lang2-bin", default=None,
                        help="Path to second language CLI binary.")
    parser.add_argument("--lang2-ext", default=".zero",
                        help="File extension for second language source (default .zero).")
    parser.add_argument("--dry-run", action="store_true",
                        help="Print task specs and exit without making LLM calls.")
    parser.add_argument("--output-dir", default=None,
                        help="Override output directory (default: bench/).")
    args = parser.parse_args()
    global PROVIDER
    PROVIDER = args.provider

    global BENCH_DIR
    if args.output_dir:
        BENCH_DIR = Path(args.output_dir)

    # Load tasks
    tasks_data = json.loads(TASKS_FILE.read_text())
    all_tasks = tasks_data["tasks"]
    if args.task:
        all_tasks = [t for t in all_tasks if t["id"] == args.task]
        if not all_tasks:
            print(f"ERROR: task '{args.task}' not found in tasks.json", file=sys.stderr)
            return 2

    if args.dry_run:
        print("Tasks:")
        for t in all_tasks:
            print(f"  [{t['id']}] {t['description'][:80]}...")
            print(f"          expected: {t['expected_output']!r}")
        return 0

    # Verify ilo
    try:
        subprocess.run([args.ilo, "--version"], capture_output=True, check=True, timeout=5)
    except (FileNotFoundError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        print(f"ERROR: ilo binary not found or not runnable: {args.ilo}", file=sys.stderr)
        return 2

    # Verify lang2 if requested
    lang2_bin: str | None = None
    if args.lang2_name and args.lang2_bin:
        try:
            subprocess.run([args.lang2_bin, "--version"], capture_output=True, timeout=5)
            lang2_bin = args.lang2_bin
        except (FileNotFoundError, subprocess.TimeoutExpired):
            print(
                f"WARNING: lang2 binary not found: {args.lang2_bin}. "
                "Skipping second language.",
                file=sys.stderr,
            )

    api_key = os.environ.get("ANTHROPIC_API_KEY", "")
    if PROVIDER == "api" and not api_key:
        print("ERROR: ANTHROPIC_API_KEY not set (required for --provider api; use --provider cli for plan)", file=sys.stderr)
        return 2

    # Determine models to run
    if args.model == "both":
        model_keys = list(MODELS.keys())
    else:
        model_keys = [args.model]

    # Determine languages
    languages = ["ilo"]
    if lang2_bin and args.lang2_name:
        languages.append(args.lang2_name)

    total_runs = len(all_tasks) * len(languages) * len(model_keys)
    print(
        f"Closed-loop bench: {len(all_tasks)} tasks × "
        f"{len(languages)} languages × {len(model_keys)} models = "
        f"{total_runs} runs  (retry_cap={args.retry_cap})"
    )

    results: list[dict[str, Any]] = []
    run_num = 0

    for task in all_tasks:
        for lang in languages:
            for model_key in model_keys:
                run_num += 1
                model_id = MODELS[model_key]
                print(
                    f"\n[{run_num}/{total_runs}] task={task['id']} "
                    f"lang={lang} model={model_key}",
                    file=sys.stderr,
                )
                r = run_task(
                    task=task,
                    lang=lang,
                    model_key=model_key,
                    model_id=model_id,
                    api_key=api_key,
                    retry_cap=args.retry_cap,
                    ilo_bin=args.ilo,
                    lang2_bin=lang2_bin,
                    lang2_ext=args.lang2_ext,
                )
                results.append(r)
                print(
                    f"  -> outcome={r['final_outcome']} "
                    f"gen_tokens={r['generation_tokens']} "
                    f"wall={r['wall_time_s']}s"
                )

    # Timestamp, not just date: an N=3 sweep runs three times in one day and a
    # date-only stamp silently overwrote runs 1 and 2 (ILO-518). Date prefix is
    # kept so files still sort chronologically.
    date_str = datetime.now(timezone.utc).strftime("%Y-%m-%d-%H%M%S")
    json_path = write_json(results, date_str)
    md_path = write_markdown(results, date_str)

    print(f"\nResults written:")
    print(f"  JSON: {json_path}")
    print(f"  MD:   {md_path}")

    # Summary table to stdout
    print("\nSummary:")
    print(f"{'task':<22} {'lang':<6} {'model':<6} {'gen_tok':>7} {'attempts':>8} {'outcome':<8} {'time':>6}")
    print("-" * 75)
    for r in results:
        att = str(r["attempts_to_success"]) if r["attempts_to_success"] else "-"
        print(
            f"{r['task']:<22} {r['language']:<6} {r['model']:<6} "
            f"{r['generation_tokens']:>7} {att:>8} {r['final_outcome']:<8} "
            f"{r['wall_time_s']:>5.1f}s"
        )

    success_count = sum(1 for r in results if r["final_outcome"] == "working")
    print(f"\n{success_count}/{total_runs} runs succeeded.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
