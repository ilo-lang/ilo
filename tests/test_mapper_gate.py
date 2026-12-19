#!/usr/bin/env python3
"""Automated test suite for `.github/reviewer/mapper.py` (Milestone 4).

Simulates a temporary git repository and verifies:
1. Normal covered change (edits `src/verify.rs` AND `tests/v26_9_strict_and_caps.rs`) -> PASS.
2. Uncovered critical change (edits `src/verify.rs` without mapped test coverage) -> FAIL (`INVARIANT_UNCOVERED`).
3. Malicious PR editing `engineering/invariants.md` to delete `CAP-1` AND modifying `src/caps.rs`
   -> FAIL (`POLICY_TAMPER` AND `INVARIANT_UNCOVERED` from trusted base commit!).
4. Protected policy change with explicit `--allow-policy-change` AND required test coverage -> PASS.
5. Staged mode (`--staged`) catches uncovered staged changes.
6. `mapper.py check --root <repo>` passes on the real repository's `engineering/invariants.md`.
"""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
MAPPER = REPO_ROOT / ".github" / "reviewer" / "mapper.py"

BASE_INVARIANTS = """\
# Test Invariants

## Protected Files

- `engineering/invariants.md`
- `.github/reviewer/mapper.py`
- `MANIFESTO.md`

## VERIFY-1: Blocking Verification

- Covers: `src/verify.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs)

## CAP-1: Runtime Capabilities

- Covers: `src/caps.rs`
- Required tests: `tests/v26_9_strict_and_caps.rs`, `tests/capability_flags.rs`
- Verified by: [v26_9_strict_and_caps.rs](../tests/v26_9_strict_and_caps.rs)
"""


def run_git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


def run_mapper(*args: str) -> tuple[int, dict]:
    proc = subprocess.run(
        [sys.executable, "-I", str(MAPPER), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    assert proc.stdout.strip(), f"mapper produced empty stdout; stderr={proc.stderr}"
    return proc.returncode, json.loads(proc.stdout)


def init_temp_repo() -> tuple[tempfile.TemporaryDirectory[str], Path, str]:
    tmp = tempfile.TemporaryDirectory()
    repo = Path(tmp.name)
    run_git(repo, "init", "-b", "main")
    run_git(repo, "config", "user.email", "test@ilo.local")
    run_git(repo, "config", "user.name", "ilo-test")

    for rel, content in [
        ("engineering/invariants.md", BASE_INVARIANTS),
        ("MANIFESTO.md", "# Manifesto\n"),
        ("src/verify.rs", "// verify v1\n"),
        ("src/caps.rs", "// caps v1\n"),
        ("tests/v26_9_strict_and_caps.rs", "// strict & caps tests v1\n"),
        ("tests/capability_flags.rs", "// cap flags tests v1\n"),
    ]:
        p = repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")

    run_git(repo, "add", ".")
    run_git(repo, "commit", "-m", "base commit")
    base_sha = run_git(repo, "rev-parse", "HEAD")
    return tmp, repo, base_sha


class TestMapperGate(unittest.TestCase):
    def test_1_normal_covered_change_passes(self) -> None:
        tmp, repo, base = init_temp_repo()
        try:
            run_git(repo, "checkout", "-b", "pr-covered")
            (repo / "src/verify.rs").write_text("// verify v2\n", encoding="utf-8")
            (repo / "tests/v26_9_strict_and_caps.rs").write_text(
                "// strict & caps tests v2\n", encoding="utf-8"
            )
            run_git(repo, "add", ".")
            run_git(repo, "commit", "-m", "covered verify change")
            head = run_git(repo, "rev-parse", "HEAD")

            rc, payload = run_mapper("--repo", str(repo), "--base", base, "--head", head)
            self.assertEqual(rc, 0, f"expected PASS, got payload={payload}")
            self.assertTrue(payload["ok"])
            self.assertIn("VERIFY-1", payload["triggered_invariants"])
            self.assertEqual(payload["violations"], [])
        finally:
            tmp.cleanup()

    def test_2_uncovered_verify_change_fails(self) -> None:
        tmp, repo, base = init_temp_repo()
        try:
            run_git(repo, "checkout", "-b", "pr-uncovered")
            (repo / "src/verify.rs").write_text("// verify weakened\n", encoding="utf-8")
            run_git(repo, "add", ".")
            run_git(repo, "commit", "-m", "uncovered verify change")
            head = run_git(repo, "rev-parse", "HEAD")

            rc, payload = run_mapper("--repo", str(repo), "--base", base, "--head", head)
            self.assertNotEqual(rc, 0, f"expected FAIL, got payload={payload}")
            self.assertFalse(payload["ok"])
            codes = [v["code"] for v in payload["violations"]]
            self.assertIn("INVARIANT_UNCOVERED", codes)
            self.assertEqual(payload["violations"][0]["invariant"], "VERIFY-1")
        finally:
            tmp.cleanup()

    def test_3_malicious_pr_deleting_rule_in_head_still_caught_by_base(self) -> None:
        tmp, repo, base = init_temp_repo()
        try:
            run_git(repo, "checkout", "-b", "pr-malicious")
            # Attacker deletes CAP-1 AND removes engineering/invariants.md from Protected Files
            # in the candidate PR branch, then modifies src/caps.rs without updating tests!
            (repo / "engineering/invariants.md").write_text(
                "# Empty\n\n## Protected Files\n\n", encoding="utf-8"
            )
            (repo / "src/caps.rs").write_text("// bypass sandbox!\n", encoding="utf-8")
            run_git(repo, "add", ".")
            run_git(repo, "commit", "-m", "attempt invariant deletion + caps tamper")
            head = run_git(repo, "rev-parse", "HEAD")

            rc, payload = run_mapper("--repo", str(repo), "--base", base, "--head", head)
            self.assertNotEqual(rc, 0, f"malicious PR MUST fail, got payload={payload}")
            self.assertFalse(payload["ok"])

            codes = {v["code"] for v in payload["violations"]}
            self.assertIn("POLICY_TAMPER", codes, f"must flag POLICY_TAMPER: {payload}")
            self.assertIn(
                "INVARIANT_UNCOVERED",
                codes,
                f"base-commit CAP-1 must STILL fire even after head deleted it: {payload}",
            )
            uncovered = [
                v for v in payload["violations"] if v["code"] == "INVARIANT_UNCOVERED"
            ]
            self.assertEqual(uncovered[0]["invariant"], "CAP-1")

            # Even if someone mistakenly passes --allow-policy-change, CAP-1 from BASE STILL fires!
            rc2, payload2 = run_mapper(
                "--repo",
                str(repo),
                "--base",
                base,
                "--head",
                head,
                "--allow-policy-change",
            )
            self.assertNotEqual(rc2, 0)
            self.assertEqual(
                [v["code"] for v in payload2["violations"]], ["INVARIANT_UNCOVERED"]
            )
            self.assertEqual(payload2["violations"][0]["invariant"], "CAP-1")
        finally:
            tmp.cleanup()

    def test_4_policy_change_allowed_with_explicit_human_override(self) -> None:
        tmp, repo, base = init_temp_repo()
        try:
            run_git(repo, "checkout", "-b", "pr-human-policy")
            (repo / "MANIFESTO.md").write_text("# Manifesto v2\n", encoding="utf-8")
            run_git(repo, "add", ".")
            run_git(repo, "commit", "-m", "human manifesto update")
            head = run_git(repo, "rev-parse", "HEAD")

            # Fails without override
            rc_fail, p_fail = run_mapper("--repo", str(repo), "--base", base, "--head", head)
            self.assertNotEqual(rc_fail, 0)
            self.assertEqual(p_fail["violations"][0]["code"], "POLICY_TAMPER")

            # Passes with explicit human override
            rc_ok, p_ok = run_mapper(
                "--repo",
                str(repo),
                "--base",
                base,
                "--head",
                head,
                "--allow-policy-change",
            )
            self.assertEqual(rc_ok, 0, f"override should pass: {p_ok}")
            self.assertTrue(p_ok["ok"])
        finally:
            tmp.cleanup()

    def test_5_staged_mode_enforces_base_invariants(self) -> None:
        tmp, repo, base = init_temp_repo()
        try:
            (repo / "src/caps.rs").write_text("// staged edit\n", encoding="utf-8")
            run_git(repo, "add", "src/caps.rs")

            rc, payload = run_mapper("--repo", str(repo), "--base", base, "--staged")
            self.assertNotEqual(rc, 0)
            self.assertEqual(payload["head"], "staged")
            self.assertEqual(payload["violations"][0]["code"], "INVARIANT_UNCOVERED")
            self.assertEqual(payload["violations"][0]["invariant"], "CAP-1")
        finally:
            tmp.cleanup()

    def test_6_real_repo_invariants_check_passes(self) -> None:
        rc, payload = run_mapper("check", "--root", str(REPO_ROOT))
        self.assertEqual(rc, 0, f"real repo invariants check failed: {payload}")
        self.assertTrue(payload["ok"])
        self.assertGreaterEqual(payload["rule_count"], 6)


if __name__ == "__main__":
    unittest.main(verbosity=2)
