#!/usr/bin/env python3
"""
Constrained-decoding benchmark: ilo (grammar-masked) vs Python (unconstrained)
using a local Qwen model via mlx-lm.

Tests the manifesto claim: if grammar-constrained decoding eliminates syntax
errors, ilo's density advantage becomes the TOTAL cost (zero repair tokens).

Usage:
  python3 scripts/constrained-bench.py --model mlx-community/Qwen2.5-7B-Instruct-4bit
  python3 scripts/constrained-bench.py --model mlx-community/Qwen2.5-3B-Instruct-4bit
"""
import argparse, json, os, subprocess, sys, tempfile, time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TASKS_FILE = REPO / "bench" / "closed-loop" / "tasks.json"
SKILLS_DIR = REPO / "skills" / "ilo"
ILO_BIN = os.environ.get("ILO", str(REPO.parent / "ilo" / "target" / "release" / "ilo"))

ILO_SYSTEM = """\
You are an ilo programming language expert. Write a complete, runnable ilo program.

Rules:
- Write compact one-liners using semicolons. Prefer inline lambdas.
- Keep under 50 lines.
- Output ONLY the ilo program, no explanation, no markdown fences.
"""

PY_SYSTEM = """\
You are a programming expert. Write a complete, runnable Python program.
Output ONLY the code, no explanation, no markdown fences.
"""


def load_skill(mod):
    p = SKILLS_DIR / f"{mod}.md"
    return p.read_text() if p.exists() else ""


def ilo_context(modules):
    mods = modules or ["ilo-language", "ilo-builtins-core", "ilo-builtins-text",
                       "ilo-builtins-math", "ilo-builtins-io"]
    mods += ["ilo-errors", "ilo-edit-loop"]
    return "\n\n".join(load_skill(m) for m in dict.fromkeys(mods))


def make_prompt(task, ctx):
    return f"Task: {task['description']}\n\nExpected output: {task['expected_output']}\n\n---DOCUMENTATION---\n{ctx}\n---END---\n"


def run_ilo(code):
    with tempfile.NamedTemporaryFile(suffix=".@", mode="w", delete=False) as f:
        f.write(code)
        path = f.name
    try:
        r = subprocess.run([ILO_BIN, path, "main"], capture_output=True, text=True, timeout=20)
        return r.stdout, r.stderr, r.returncode
    except subprocess.TimeoutExpired:
        return "", "timeout", 1
    finally:
        os.unlink(path)


def run_python(code):
    with tempfile.NamedTemporaryFile(suffix=".py", mode="w", delete=False) as f:
        f.write(code)
        path = f.name
    try:
        r = subprocess.run(["python3", path], capture_output=True, text=True, timeout=20)
        return r.stdout, r.stderr, r.returncode
    except subprocess.TimeoutExpired:
        return "", "timeout", 1
    finally:
        os.unlink(path)


def classify(expected, stdout, rc):
    if rc != 0:
        return "failed"
    if stdout.strip() == expected.replace("\\n", "\n").strip():
        return "working"
    return "partial"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--model", default="mlx-community/Qwen2.5-7B-Instruct-4bit")
    parser.add_argument("--task", default=None)
    parser.add_argument("--max-tokens", type=int, default=512)
    args = parser.parse_args()

    import mlx_lm
    print(f"Loading {args.model}...", file=sys.stderr)
    t0 = time.time()
    model, tokenizer = mlx_lm.load(args.model)
    print(f"Loaded in {time.time()-t0:.1f}s", file=sys.stderr)

    # Import constrain processor
    sys.path.insert(0, str(REPO / "scripts"))
    from ilo_constrain_processor_v2 import IloConstrainProcessorV2 as IloConstrainProcessor
    # Get actual vocab size from tokenizer
    try:
        vocab_size = len(tokenizer)
    except TypeError:
        vocab_size = tokenizer.vocab_size if hasattr(tokenizer, 'vocab_size') else 152064
    constrain = IloConstrainProcessor(tokenizer, vocab_size)
    print(f"Constrain processor ready (vocab={constrain.vocab_size})", file=sys.stderr)

    tasks = json.loads(TASKS_FILE.read_text())["tasks"]
    if args.task:
        tasks = [t for t in tasks if t["id"] == args.task]

    results = []
    for task in tasks:
        for lang in ["ilo", "python"]:
            t0 = time.time()
            if lang == "ilo":
                ctx = ilo_context(task.get("modules"))
                system = ILO_SYSTEM
            else:
                ctx = f"(Write standard Python 3.)"
                system = PY_SYSTEM

            user = make_prompt(task, ctx)
            messages = [{"role": "system", "content": system}, {"role": "user", "content": user}]
            prompt = tokenizer.apply_chat_template(messages, tokenize=False, add_generation_prompt=True)
            prompt_tokens = len(tokenizer.encode(prompt))

            if lang == "ilo":
                # Use stream_generate with logits_processors (plural list)
                text = ""
                for response in mlx_lm.stream_generate(
                    model, tokenizer, prompt=prompt,
                    max_tokens=args.max_tokens,
                    logits_processors=[constrain],
                ):
                    text += response.text if hasattr(response, 'text') else str(response)
            else:
                text = ""
                for response in mlx_lm.stream_generate(
                    model, tokenizer, prompt=prompt,
                    max_tokens=args.max_tokens,
                ):
                    text += response.text if hasattr(response, 'text') else str(response)

            gen_tokens = len(tokenizer.encode(text))
            wall = time.time() - t0

            # Strip fences
            text = text.strip()
            if text.startswith("```"):
                lines = text.split("\n")
                text = "\n".join(lines[1:-1] if lines[-1].strip() == "```" else lines[1:])

            # Run
            if lang == "ilo":
                stdout, stderr, rc = run_ilo(text)
            else:
                stdout, stderr, rc = run_python(text)
            outcome = classify(task["expected_output"], stdout, rc)

            results.append({
                "task": task["id"], "lang": lang,
                "gen_tokens": gen_tokens, "outcome": outcome, "wall": round(wall, 1),
            })
            print(f"  {task['id']:25} {lang:7} tok={gen_tokens:>4} {outcome:8} {wall:.1f}s", file=sys.stderr)

    # Summary
    print("\n" + "="*65)
    print(f"{'task':25} {'ilo':>6} {'py':>6} {'winner':>8} {'ilo_out':>8}")
    print("-"*65)
    from collections import defaultdict
    d = defaultdict(dict)
    for r in results:
        d[r["task"]][r["lang"]] = r

    iw = pw = 0
    for task in tasks:
        t = task["id"]
        ir = d[t].get("ilo", {})
        pr = d[t].get("python", {})
        it = ir.get("gen_tokens", 0)
        pt = pr.get("gen_tokens", 0)
        io = ir.get("outcome", "?")
        if io != "working":
            w = "ILO FAIL"
        elif it < pt:
            w = "ILO"; iw += 1
        else:
            w = "PYTHON"; pw += 1
        print(f"{t:25} {it:>6} {pt:>6} {w:>8} {io:>8}")

    print(f"\nilo wins {iw}  python wins {pw}")
    ilo_w = [r["gen_tokens"] for r in results if r["lang"]=="ilo" and r["outcome"]=="working"]
    py_w = [r["gen_tokens"] for r in results if r["lang"]=="python" and r["outcome"]=="working"]
    if ilo_w and py_w:
        im = sum(ilo_w)//len(ilo_w)
        pm = sum(py_w)//len(py_w)
        print(f"Working mean: ilo={im}  py={pm}  delta={((1-im/pm)*100):+.0f}%")


if __name__ == "__main__":
    main()
