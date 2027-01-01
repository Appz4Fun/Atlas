"""Unit tests for the docker workflow cache-to runner-name guard."""

from __future__ import annotations

import pathlib
import re
import unittest

DOCKER_WORKFLOW = (
    pathlib.Path(__file__).resolve().parents[2] / ".github" / "workflows" / "docker.yml"
)


def _eval_cache_to(expr: str, runner_name: str) -> str:
    """Evaluate the expected GitHub Actions cache-to ternary expression."""
    match = re.fullmatch(
        r"\$\{\{\s*!startsWith\(runner\.name,\s*'([^']+)'\)\s*&&\s*'([^']*)'\s*\|\|\s*'([^']*)'\s*\}\}",
        expr.strip(),
    )
    if match is None:
        raise AssertionError(f"Unexpected cache-to expression: {expr!r}")
    prefix, non_spot_val, spot_val = match.groups()
    cond = not runner_name.startswith(prefix)
    # GitHub Actions evaluates `cond && non_spot_val || spot_val` using JS-like truthiness.
    lhs = non_spot_val if cond else False
    return lhs if lhs else spot_val


class DockerWorkflowCacheToTests(unittest.TestCase):
    def test_cache_to_disabled_on_spot_runners_and_enabled_elsewhere(self) -> None:
        text = DOCKER_WORKFLOW.read_text(encoding="utf-8")
        match = re.search(r"^\s*cache-to:\s*(.+)$", text, flags=re.MULTILINE)
        self.assertIsNotNone(match, "docker.yml must define cache-to")
        expr = match.group(1)

        self.assertEqual(_eval_cache_to(expr, "spot-ci-amd64-1"), "")
        self.assertEqual(_eval_cache_to(expr, "spot-arm64-2"), "")
        self.assertEqual(_eval_cache_to(expr, "peladn1"), "type=gha,mode=min")
        self.assertEqual(_eval_cache_to(expr, "r1"), "type=gha,mode=min")


if __name__ == "__main__":
    unittest.main()
