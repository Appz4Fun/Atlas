"""Unit tests for the macOS overflow runner selector."""

from __future__ import annotations

import pathlib
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import select_macos_runner as selector


def _runner(
    name: str,
    labels: list[str],
    *,
    status: str = "online",
    busy: bool = False,
) -> dict[str, object]:
    return {
        "name": name,
        "status": status,
        "busy": busy,
        "labels": [{"name": label} for label in labels],
    }


class SelectMacosRunnerTests(unittest.TestCase):
    def test_disabled_or_unconfigured_skips_api_calls(self) -> None:
        calls: list[str] = []

        def fail_tok(_timeout: float) -> str:
            calls.append("token")
            raise AssertionError("should not request token when disabled")

        def fail_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            calls.append(path)
            raise AssertionError("should not call API when disabled")

        with tempfile.TemporaryDirectory() as tmp:
            out_path = str(pathlib.Path(tmp) / "out.txt")
            runs_on, overflow = selector.select_runner(
                enabled=False,
                overflow_runner="warp-macos-26-arm64-6x",
                max_active=3,
                org="example-org",
                repos=["example-org/app"],
                get_token_fn=fail_tok,
                get_json_fn=fail_get,
                github_output=out_path,
            )
            self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
            self.assertFalse(overflow)
            self.assertEqual(calls, [])
            content = pathlib.Path(out_path).read_text(encoding="utf-8")
            self.assertIn("overflow=false", content)

    def test_mixed_arm64_and_x64_capacity_requires_full_default_label_set(self) -> None:
        # Busy ARM64 runners plus an idle X64 runner that carries self-hosted + macos-latest
        # must still trigger overflow because X64 cannot satisfy ARM64 DEFAULT_RUNS_ON.
        runners = [
            _runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=True),
            _runner("local-x64-1", ["self-hosted", "macOS", "X64", "macos-latest"], busy=False),
        ]

        def fake_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            if path.startswith("/orgs/"):
                return {"total_count": len(runners), "runners": runners}
            if "/actions/runs?" in path:
                return {"workflow_runs": []}
            raise AssertionError(f"Unexpected path: {path}")

        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=3,
            org="example-org",
            repos=["example-org/app-a", "example-org/app-b"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=fake_get,
        )
        self.assertEqual(runs_on, ["warp-macos-26-arm64-6x"])
        self.assertTrue(overflow)

    def test_eligible_arm64_idle_runner_short_circuits_job_scan(self) -> None:
        runners = [
            _runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=False),
        ]
        seen_paths: list[str] = []

        def fake_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            seen_paths.append(path)
            if path.startswith("/orgs/"):
                return {"total_count": len(runners), "runners": runners}
            raise AssertionError(f"Job scan should be skipped when local ARM64 is idle: {path}")

        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=3,
            org="example-org",
            repos=["example-org/app-a"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=fake_get,
        )
        self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
        self.assertFalse(overflow)
        self.assertEqual(len(seen_paths), 1)

    def test_active_overflow_cap_via_empirical_runner_names_and_queued_jobs(self) -> None:
        # Case 1: Empirical registered runner name warp-6x-arm64-* counts toward cap
        runners_capped = [
            _runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=True),
            _runner("warp-6x-arm64-abc123", ["custom"], status="online", busy=False),
        ]
        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=1,
            org="example-org",
            repos=["example-org/app-a"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=lambda p, _tok, _t: {"total_count": 2, "runners": runners_capped} if p.startswith("/orgs/") else {"workflow_runs": []},
        )
        self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
        self.assertFalse(overflow)

        # Case 2: Queued/in_progress overflow jobs across repos reach cap and stop early
        runners_busy = [_runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=True)]
        lock = threading.Lock()
        job_calls = 0

        def fake_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            nonlocal job_calls
            if path.startswith("/orgs/"):
                return {"total_count": 1, "runners": runners_busy}
            if "status=in_progress" in path:
                return {"workflow_runs": [{"id": i} for i in range(1, 20)]}
            if "status=queued" in path:
                return {"workflow_runs": []}
            if "/jobs?" in path:
                with lock:
                    job_calls += 1
                return {"jobs": [{"status": "queued", "labels": ["warp-macos-26-arm64-6x"], "runner_name": ""}]}
            raise AssertionError(f"Unexpected path: {path}")

        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=2,
            org="example-org",
            repos=["example-org/app-a"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=fake_get,
        )
        self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
        self.assertFalse(overflow)
        self.assertLessEqual(job_calls, 8)

    def test_paginates_active_runs_beyond_page_one(self) -> None:
        runners_busy = [_runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=True)]

        def fake_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            if path.startswith("/orgs/"):
                return {"total_count": 1, "runners": runners_busy}
            if "status=in_progress" in path:
                return {"total_count": 0, "workflow_runs": []}
            if "status=queued" in path and path.endswith("&page=1"):
                return {"total_count": 105, "workflow_runs": [{"id": i} for i in range(1, 101)]}
            if "status=queued" in path and path.endswith("&page=2"):
                return {"total_count": 105, "workflow_runs": [{"id": i} for i in range(101, 106)]}
            if "/actions/runs/105/jobs?" in path:
                return {"total_count": 1, "jobs": [{"status": "queued", "labels": ["warp-macos-26-arm64-6x"], "runner_name": ""}]}
            if "/jobs?" in path:
                return {"total_count": 1, "jobs": [{"status": "queued", "labels": ["self-hosted", "home-linux"], "runner_name": ""}]}
            raise AssertionError(f"Unexpected path: {path}")

        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=1,
            org="example-org",
            repos=["example-org/app-a"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=fake_get,
        )
        self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
        self.assertFalse(overflow)

    def test_slow_high_volume_scan_hits_deadline_and_falls_back_promptly(self) -> None:
        runners_busy = [_runner("local-arm64-1", ["self-hosted", "macOS", "ARM64", "macos-latest"], busy=True)]

        def slow_get(path: str, _tok: str, _timeout: float) -> dict[str, object]:
            if path.startswith("/orgs/"):
                return {"total_count": 1, "runners": runners_busy}
            if "status=in_progress" in path:
                return {"workflow_runs": [{"id": i} for i in range(1, 51)]}
            if "status=queued" in path:
                return {"workflow_runs": []}
            if "/jobs?" in path:
                time.sleep(0.5)
                return {"jobs": []}
            raise AssertionError(f"Unexpected path: {path}")

        started = time.monotonic()
        runs_on, overflow = selector.select_runner(
            enabled=True,
            overflow_runner="warp-macos-26-arm64-6x",
            max_active=3,
            org="example-org",
            repos=["example-org/app-a", "example-org/app-b", "example-org/app-c"],
            get_token_fn=lambda _t: "tok",
            get_json_fn=slow_get,
            scan_timeout_seconds=0.15,
        )
        elapsed = time.monotonic() - started
        self.assertEqual(runs_on, selector.DEFAULT_RUNS_ON)
        self.assertFalse(overflow)
        self.assertLess(elapsed, 1.0)


if __name__ == "__main__":
    unittest.main()
