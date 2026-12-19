#!/usr/bin/env python3
"""Struct-style base-commit CI invariant gate for ilo.

Security model (trusted-base-only mapping):
- Reads `engineering/invariants.md` STRICTLY from the trusted `--base` git ref
  via `git show <base>:engineering/invariants.md`. NEVER reads invariant or
  policy definitions from `<head>` or the working tree.
- Consequently, a candidate PR cannot edit `engineering/invariants.md` to
  delete a rule or remove a protected file to hide an invariant violation.
- Maps both old and new filenames on git renames (`-M`).
- Fails closed (non-zero exit + structured JSON) on:
  1. `POLICY_TAMPER`: PR modifies protected policy/invariant files
     (`engineering/invariants.md`, `.github/reviewer/mapper.py`, `MANIFESTO.md`,
     or any file listed in base `## Protected Files`) without the explicit
     human override flag `--allow-policy-change`.
  2. `INVARIANT_UNCOVERED`: PR modifies a path matched by a base invariant's
     `Covers:` globs without touching at least one of its `Required tests:`.
  3. `BASE_INVARIANTS_MISSING`: Base commit does not contain the invariants file.

Also supports `check --root <dir>` to verify `engineering/invariants.md`
has no symlinks, duplicate IDs, malformed rules, or broken file references.
"""

from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import List, Sequence, Tuple

DEFAULT_INVARIANTS_PATH = "engineering/invariants.md"

# Always protected regardless of what a PR (or even a minimal invariants file) declares.
HARDCODED_PROTECTED = (
    "engineering/invariants.md",
    ".github/reviewer/mapper.py",
    "MANIFESTO.md",
)

INVARIANT_HEADING_RE = re.compile(r"^##\s+([A-Z][A-Z0-9_-]*-\d+)\s*:\s*(.+?)\s*$")
BACKTICK_ITEM_RE = re.compile(r"`([^`]+)`")
MD_LINK_RE = re.compile(r"\[[^\]]+\]\(([^)#]+)(?:#[^)]*)?\)")


@dataclass(frozen=True)
class InvariantRule:
    rule_id: str
    title: str
    covers: Tuple[str, ...]
    required_tests: Tuple[str, ...]
    verified_links: Tuple[str, ...]


def parse_invariants_markdown(text: str) -> Tuple[List[str], List[InvariantRule]]:
    """Parse `## Protected Files` and `## <ID>: <title>` rules from markdown."""
    protected: List[str] = []
    rules: List[InvariantRule] = []

    in_protected = False
    cur_id: str | None = None
    cur_title: str = ""
    cur_covers: List[str] = []
    cur_tests: List[str] = []
    cur_links: List[str] = []

    def flush_rule() -> None:
        nonlocal cur_id, cur_title, cur_covers, cur_tests, cur_links
        if cur_id is not None:
            rules.append(
                InvariantRule(
                    rule_id=cur_id,
                    title=cur_title,
                    covers=tuple(cur_covers),
                    required_tests=tuple(cur_tests),
                    verified_links=tuple(cur_links),
                )
            )
        cur_id = None
        cur_title = ""
        cur_covers = []
        cur_tests = []
        cur_links = []

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if line.startswith("## "):
            flush_rule()
            in_protected = False
            if line.lower() == "## protected files":
                in_protected = True
                continue
            m = INVARIANT_HEADING_RE.match(line)
            if m:
                cur_id = m.group(1)
                cur_title = m.group(2)
            continue

        if in_protected:
            if line.startswith("- "):
                items = BACKTICK_ITEM_RE.findall(line)
                if items:
                    protected.extend(items)
                else:
                    val = line[2:].strip()
                    if val:
                        protected.append(val)
            continue

        if cur_id is not None:
            low = line.lower()
            if low.startswith("- covers:"):
                cur_covers.extend(BACKTICK_ITEM_RE.findall(line))
            elif low.startswith("- required tests:"):
                cur_tests.extend(BACKTICK_ITEM_RE.findall(line))
            elif low.startswith("- verified by:"):
                cur_links.extend(MD_LINK_RE.findall(line))

    flush_rule()
    return protected, rules


def _run_git(repo: Path, args: Sequence[str]) -> Tuple[int, str, str]:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.returncode, proc.stdout, proc.stderr


def load_base_invariants(repo: Path, base_ref: str, invariants_path: str) -> str:
    """Strictly load invariants markdown from `<base_ref>:<invariants_path>`."""
    rc, out, err = _run_git(repo, ["show", f"{base_ref}:{invariants_path}"])
    if rc != 0:
        raise RuntimeError(
            f"unable to read trusted base invariants via `git show {base_ref}:{invariants_path}`: {err.strip()}"
        )
    return out


def collect_changed_paths(
    repo: Path,
    base_ref: str,
    head_ref: str | None,
    staged: bool,
) -> List[str]:
    """Return sorted list of all changed paths (including both sides of renames)."""
    if staged:
        args = ["diff", "--cached", "--name-status", "-M"]
    elif head_ref is not None:
        args = ["diff", "--name-status", "-M", f"{base_ref}", f"{head_ref}"]
    else:
        args = ["diff", "--name-status", "-M", base_ref]

    rc, out, err = _run_git(repo, args)
    if rc != 0:
        raise RuntimeError(f"git diff failed: {err.strip()}")

    changed: set[str] = set()
    for line in out.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) < 2:
            continue
        status = parts[0]
        if (status.startswith("R") or status.startswith("C")) and len(parts) >= 3:
            # Record both old and new paths so renames cannot bypass coverage or policy protection.
            changed.add(parts[1].strip())
            changed.add(parts[2].strip())
        else:
            changed.add(parts[1].strip())
    return sorted(changed)


def matches_any_glob(path: str, globs: Sequence[str]) -> bool:
    for pattern in globs:
        if fnmatch.fnmatchcase(path, pattern):
            return True
    return False


def evaluate_gate(
    repo: Path,
    base_ref: str,
    head_ref: str | None,
    staged: bool,
    allow_policy_change: bool,
    invariants_path: str = DEFAULT_INVARIANTS_PATH,
) -> Tuple[int, dict]:
    """Evaluate the base-commit invariant gate and return (exit_code, json_payload)."""
    try:
        base_md = load_base_invariants(repo, base_ref, invariants_path)
    except RuntimeError as exc:
        return 1, {
            "ok": False,
            "base": base_ref,
            "head": "staged" if staged else (head_ref or "worktree"),
            "changed_paths": [],
            "triggered_invariants": [],
            "violations": [
                {
                    "code": "BASE_INVARIANTS_MISSING",
                    "message": str(exc),
                }
            ],
        }

    protected_from_base, rules = parse_invariants_markdown(base_md)
    protected_patterns = sorted(
        set(protected_from_base) | set(HARDCODED_PROTECTED) | {invariants_path}
    )

    try:
        changed_paths = collect_changed_paths(repo, base_ref, head_ref, staged)
    except RuntimeError as exc:
        return 1, {
            "ok": False,
            "base": base_ref,
            "head": "staged" if staged else (head_ref or "worktree"),
            "changed_paths": [],
            "triggered_invariants": [],
            "violations": [
                {
                    "code": "GIT_DIFF_FAILED",
                    "message": str(exc),
                }
            ],
        }

    violations: List[dict] = []
    triggered_invariants: List[str] = []

    # 1. Protected policy / invariant tamper check (strictly from base commit rules).
    if not allow_policy_change:
        for path in changed_paths:
            if matches_any_glob(path, protected_patterns):
                violations.append(
                    {
                        "code": "POLICY_TAMPER",
                        "path": path,
                        "message": (
                            f"protected invariant/policy file '{path}' was modified without "
                            "--allow-policy-change human override"
                        ),
                    }
                )

    # 2. Mapped critical source file -> required test coverage check (strictly from base rules).
    for rule in rules:
        matched_sources = [p for p in changed_paths if matches_any_glob(p, rule.covers)]
        if not matched_sources:
            continue
        triggered_invariants.append(rule.rule_id)
        if not rule.required_tests:
            continue
        matched_tests = [
            p for p in changed_paths if matches_any_glob(p, rule.required_tests)
        ]
        if not matched_tests:
            violations.append(
                {
                    "code": "INVARIANT_UNCOVERED",
                    "invariant": rule.rule_id,
                    "title": rule.title,
                    "matched_paths": matched_sources,
                    "required_tests": list(rule.required_tests),
                    "message": (
                        f"invariant {rule.rule_id} ({rule.title}) triggered by "
                        f"{', '.join(matched_sources)}, but none of its required test "
                        f"suites ({', '.join(rule.required_tests)}) were updated/covered"
                    ),
                }
            )

    ok = len(violations) == 0
    payload = {
        "ok": ok,
        "base": base_ref,
        "head": "staged" if staged else (head_ref or "worktree"),
        "changed_paths": changed_paths,
        "triggered_invariants": triggered_invariants,
        "violations": violations,
    }
    return (0 if ok else 1), payload


def check_invariants_integrity(
    root: Path, invariants_path: str = DEFAULT_INVARIANTS_PATH
) -> Tuple[int, dict]:
    """Validate engineering/invariants.md structure, symlinks, unique IDs, and links."""
    inv_file = root / invariants_path
    errors: List[str] = []

    if inv_file.is_symlink():
        errors.append(f"{invariants_path} must not be a symlink")
    if not inv_file.is_file():
        return 1, {"ok": False, "errors": [f"missing {invariants_path}"]}

    text = inv_file.read_text(encoding="utf-8")
    protected, rules = parse_invariants_markdown(text)

    if not protected:
        errors.append("no protected files declared in `## Protected Files`")
    if not rules:
        errors.append("no invariant rules found")

    seen_ids: set[str] = set()
    for rule in rules:
        if rule.rule_id in seen_ids:
            errors.append(f"duplicate invariant ID: {rule.rule_id}")
        seen_ids.add(rule.rule_id)
        if not rule.covers:
            errors.append(f"{rule.rule_id}: missing `Covers:` entries")
        if not rule.required_tests:
            errors.append(f"{rule.rule_id}: missing `Required tests:` entries")
        for pat in (*rule.covers, *rule.required_tests):
            if not any(ch in pat for ch in "*?["):
                target = root / pat
                if target.is_symlink():
                    errors.append(f"{rule.rule_id}: referenced path '{pat}' is a symlink")
                elif not target.exists():
                    errors.append(f"{rule.rule_id}: referenced path '{pat}' does not exist")
        for link in rule.verified_links:
            resolved = (inv_file.parent / link).resolve()
            try:
                resolved.relative_to(root.resolve())
            except ValueError:
                errors.append(f"{rule.rule_id}: link '{link}' escapes repository root")
                continue
            if not resolved.exists():
                errors.append(f"{rule.rule_id}: broken Verified by link '{link}'")

    return (0 if not errors else 1), {
        "ok": len(errors) == 0,
        "protected_count": len(protected),
        "rule_count": len(rules),
        "errors": errors,
    }


def main(argv: Sequence[str] | None = None) -> int:
    args_list = list(sys.argv[1:] if argv is None else argv)

    if args_list and args_list[0] == "check":
        parser = argparse.ArgumentParser(
            prog="mapper.py check",
            description="Validate engineering/invariants.md integrity",
        )
        parser.add_argument("--root", default=".", help="Repository root directory")
        parser.add_argument(
            "--invariants-path",
            default=DEFAULT_INVARIANTS_PATH,
            help="Relative path to invariants markdown file",
        )
        ns = parser.parse_args(args_list[1:])
        code, payload = check_invariants_integrity(Path(ns.root), ns.invariants_path)
        print(json.dumps(payload, indent=2, sort_keys=True))
        return code

    parser = argparse.ArgumentParser(
        prog="mapper.py",
        description="Struct-style trusted-base CI invariant gate",
    )
    parser.add_argument(
        "--repo", default=".", help="Git repository path (default: current directory)"
    )
    parser.add_argument(
        "--base",
        default="HEAD",
        help="Trusted base git ref from which invariants.md is strictly loaded",
    )
    parser.add_argument(
        "--head",
        default=None,
        help="Candidate head git ref (omit for working tree diff against --base)",
    )
    parser.add_argument(
        "--staged",
        action="store_true",
        help="Inspect staged index changes (`git diff --cached`) against --base",
    )
    parser.add_argument(
        "--allow-policy-change",
        action="store_true",
        help="Explicit human override allowing edits to protected policy/invariant files",
    )
    parser.add_argument(
        "--invariants-path",
        default=DEFAULT_INVARIANTS_PATH,
        help="Relative path to invariants markdown file inside --base",
    )
    ns = parser.parse_args(args_list)

    code, payload = evaluate_gate(
        repo=Path(ns.repo),
        base_ref=ns.base,
        head_ref=ns.head,
        staged=ns.staged,
        allow_policy_change=ns.allow_policy_change,
        invariants_path=ns.invariants_path,
    )
    print(json.dumps(payload, indent=2, sort_keys=True))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
