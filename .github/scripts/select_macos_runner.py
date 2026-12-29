"""Select self-hosted or WarpBuild overflow macOS runner based on live queue capacity."""

from __future__ import annotations

import base64
import concurrent.futures
import json
import os
import subprocess
import tempfile
import time
from typing import Any, Callable
import urllib.request

# Best-effort soft cap (runner snapshot + active overflow jobs); workflows stay read-only while hard spend/concurrency limits live out-of-band.
DEFAULT_RUNS_ON = ["self-hosted", "macOS", "ARM64", "macos-latest"]
DEFAULT_LABELS_LOWER = {label.lower() for label in DEFAULT_RUNS_ON}
SCAN_TIMEOUT_SECONDS = 45.0
PER_REQUEST_MAX_TIMEOUT_SECONDS = 10.0


def emit_output(runs_on: list[str], overflow: bool, github_output: str | None = None) -> None:
    """Write runner selection outputs to GITHUB_OUTPUT when configured."""
    out_path = github_output if github_output is not None else os.environ.get("GITHUB_OUTPUT")
    if not out_path:
        return
    with open(out_path, "a", encoding="utf-8") as fh:
        fh.write(f"runs_on={json.dumps(runs_on)}\n")
        fh.write(f"overflow={'true' if overflow else 'false'}\n")


def _b64u(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _remaining_timeout(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("overflow scan deadline exceeded")
    return min(PER_REQUEST_MAX_TIMEOUT_SECONDS, remaining)


def fetch_installation_token(app_id: str, install_id: str, app_key: str, timeout: float = 10.0) -> str:
    """Mint a GitHub App JWT and exchange it for a read-only installation token."""
    now = int(time.time())
    header = _b64u(json.dumps({"alg": "RS256", "typ": "JWT"}, separators=(",", ":")).encode())
    payload = _b64u(json.dumps({"iat": now - 60, "exp": now + 300, "iss": app_id}, separators=(",", ":")).encode())
    signing_input = f"{header}.{payload}".encode("ascii")

    with tempfile.TemporaryDirectory() as tmpdir:
        key_path = os.path.join(tmpdir, "app.pem")
        fd = os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as kf:
            kf.write(app_key)
            if not app_key.endswith("\n"):
                kf.write("\n")
        sig = subprocess.check_output(
            ["openssl", "dgst", "-sha256", "-sign", key_path],
            input=signing_input,
            timeout=min(10.0, max(1.0, timeout)),
        )
    jwt_tok = f"{header}.{payload}.{_b64u(sig)}"

    tok_req = urllib.request.Request(
        f"https://api.github.com/app/installations/{install_id}/access_tokens",
        data=json.dumps({"permissions": {"organization_self_hosted_runners": "read", "actions": "read"}}).encode(),
        headers={
            "Authorization": f"Bearer {jwt_tok}",
            "Accept": "application/vnd.github+json",
            "Content-Type": "application/json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
        method="POST",
    )
    with urllib.request.urlopen(tok_req, timeout=timeout) as resp:
        return str(json.loads(resp.read().decode())["token"])


def gh_get_json(path: str, token: str, timeout: float = 10.0) -> dict[str, Any]:
    """Perform a GitHub REST GET request returning decoded JSON."""
    req = urllib.request.Request(
        f"https://api.github.com{path}",
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode())


def is_overflow_target(labels_lower: set[str], runner_name: str, overflow_target_lower: str) -> bool:
    """Return True if a runner or job belongs to WarpBuild overflow capacity."""
    return (
        (bool(overflow_target_lower) and overflow_target_lower in labels_lower)
        or any(label.startswith("warp-macos-") for label in labels_lower)
        or runner_name.strip().lower().startswith("warp-")
    )


def count_runners(runners: list[dict[str, Any]], overflow_runner: str) -> tuple[int, int, int]:
    """Return (online_local, idle_local, active_runners) from org runners list."""
    overflow_target_lower = overflow_runner.strip().lower()
    online_local = 0
    idle_local = 0
    active_runners = 0

    for runner in runners:
        labels_lower = {
            str(label.get("name", "")).strip().lower()
            for label in (runner.get("labels") or [])
            if str(label.get("name", "")).strip()
        }
        rname = str(runner.get("name") or "")
        status = str(runner.get("status") or "").strip().lower()
        busy = bool(runner.get("busy"))

        if is_overflow_target(labels_lower, rname, overflow_target_lower):
            if status == "online" or busy:
                active_runners += 1
        elif DEFAULT_LABELS_LOWER.issubset(labels_lower):
            if status == "online":
                online_local += 1
                if not busy:
                    idle_local += 1

    return online_local, idle_local, active_runners


def scan_active_overflow_jobs(
    repos: list[str],
    *,
    overflow_runner: str,
    max_active: int,
    token: str,
    get_json_fn: Callable[[str, str, float], dict[str, Any]],
    deadline: float,
    max_workers: int = 4,
) -> int:
    """Count active queued/in-progress overflow jobs with strict overall deadline and early stop."""
    if not repos or max_active <= 0:
        return 0

    overflow_target_lower = overflow_runner.strip().lower()

    def repo_runs(repo: str) -> list[tuple[str, int]]:
        out: list[tuple[str, int]] = []
        seen_runs: set[int] = set()
        for status in ("in_progress", "queued"):
            status_seen = 0
            for page in range(1, 21):
                body = get_json_fn(
                    f"/repos/{repo}/actions/runs?status={status}&per_page=100&page={page}",
                    token,
                    _remaining_timeout(deadline),
                )
                batch = body.get("workflow_runs") or []
                for run in batch:
                    rid = int(run["id"])
                    if rid not in seen_runs:
                        seen_runs.add(rid)
                        out.append((repo, rid))
                status_seen += len(batch)
                raw_total = body.get("total_count")
                if len(batch) < 100 or (raw_total is not None and status_seen >= int(raw_total)):
                    break
            else:
                raise RuntimeError(f"active run pagination ceiling exceeded for status={status}")
        return out

    def run_overflow_jobs(item: tuple[str, int]) -> int:
        repo, run_id = item
        count = 0
        seen_jobs = 0
        for page in range(1, 21):
            body = get_json_fn(
                f"/repos/{repo}/actions/runs/{run_id}/jobs?filter=latest&per_page=100&page={page}",
                token,
                _remaining_timeout(deadline),
            )
            batch = body.get("jobs") or []
            for job in batch:
                if str(job.get("status") or "").strip().lower() in ("queued", "in_progress", "waiting", "pending"):
                    jlabels = {str(label).strip().lower() for label in (job.get("labels") or []) if str(label).strip()}
                    jrname = str(job.get("runner_name") or "")
                    if is_overflow_target(jlabels, jrname, overflow_target_lower):
                        count += 1
            seen_jobs += len(batch)
            raw_total = body.get("total_count")
            if len(batch) < 100 or (raw_total is not None and seen_jobs >= int(raw_total)):
                break
        else:
            raise RuntimeError(f"job pagination ceiling exceeded for run {run_id}")
        return count

    pool = concurrent.futures.ThreadPoolExecutor(max_workers=max_workers)
    all_futures: set[concurrent.futures.Future[Any]] = set()
    try:
        run_futures = {pool.submit(repo_runs, repo) for repo in repos}
        all_futures.update(run_futures)
        rem = deadline - time.monotonic()
        if rem <= 0:
            raise TimeoutError("overflow scan deadline exceeded before repo run query")
        done_runs, pending_runs = concurrent.futures.wait(
            run_futures,
            timeout=rem,
            return_when=concurrent.futures.ALL_COMPLETED,
        )
        if pending_runs:
            for fut in pending_runs:
                fut.cancel()
            raise TimeoutError("repo run scan exceeded deadline")

        run_pairs = list(dict.fromkeys(pair for fut in done_runs for pair in fut.result()))
        if not run_pairs:
            return 0

        run_iter = iter(run_pairs)
        pending_jobs: set[concurrent.futures.Future[int]] = set()
        for pair in run_iter:
            fut = pool.submit(run_overflow_jobs, pair)
            pending_jobs.add(fut)
            all_futures.add(fut)
            if len(pending_jobs) >= max_workers:
                break

        active_jobs = 0
        while pending_jobs:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError("job scan exceeded deadline")
            done_jobs, pending_jobs = concurrent.futures.wait(
                pending_jobs,
                timeout=rem,
                return_when=concurrent.futures.FIRST_COMPLETED,
            )
            if not done_jobs:
                raise TimeoutError("job scan stalled past deadline")
            for fut in done_jobs:
                active_jobs += fut.result()
            if active_jobs >= max_active:
                for rem_fut in pending_jobs:
                    rem_fut.cancel()
                pending_jobs.clear()
                break
            while len(pending_jobs) < max_workers:
                try:
                    pair = next(run_iter)
                except StopIteration:
                    break
                fut = pool.submit(run_overflow_jobs, pair)
                pending_jobs.add(fut)
                all_futures.add(fut)

        return active_jobs
    finally:
        for fut in all_futures:
            fut.cancel()
        pool.shutdown(wait=False, cancel_futures=True)


def select_runner(
    *,
    enabled: bool,
    overflow_runner: str,
    max_active: int,
    org: str,
    repos: list[str],
    get_token_fn: Callable[[float], str],
    get_json_fn: Callable[[str, str, float], dict[str, Any]] = gh_get_json,
    scan_timeout_seconds: float = SCAN_TIMEOUT_SECONDS,
    github_output: str | None = None,
) -> tuple[list[str], bool]:
    """Choose overflow runner or default runner, failing closed to default on errors or timeouts."""
    if not (enabled and overflow_runner and max_active > 0 and org):
        print("macos runner selection: overflow disabled or unconfigured -> default")
        emit_output(DEFAULT_RUNS_ON, False, github_output)
        return DEFAULT_RUNS_ON, False

    try:
        timeout_budget = max(0.05, float(scan_timeout_seconds))
        deadline = time.monotonic() + timeout_budget
        gh_tok = get_token_fn(_remaining_timeout(deadline))

        runners: list[dict[str, Any]] = []
        for page in range(1, 6):
            body = get_json_fn(
                f"/orgs/{org}/actions/runners?per_page=100&page={page}",
                gh_tok,
                _remaining_timeout(deadline),
            )
            batch = body.get("runners") or []
            runners.extend(batch)
            if len(runners) >= int(body.get("total_count") or 0) or not batch:
                break

        online_local, idle_local, active_runners = count_runners(runners, overflow_runner)
        if idle_local > 0 or active_runners >= max_active:
            active_jobs = 0
        else:
            active_jobs = scan_active_overflow_jobs(
                repos,
                overflow_runner=overflow_runner,
                max_active=max_active,
                token=gh_tok,
                get_json_fn=get_json_fn,
                deadline=deadline,
            )

        active_overflow = max(active_runners, active_jobs)
        use_overflow = idle_local == 0 and active_overflow < max_active
        chosen = [overflow_runner] if use_overflow else DEFAULT_RUNS_ON
        print(
            f"macos runner selection: online_local={online_local} idle_local={idle_local} "
            f"active_runners={active_runners} active_jobs={active_jobs} "
            f"active_overflow={active_overflow}/{max_active} -> overflow={use_overflow}"
        )
        emit_output(chosen, use_overflow, github_output)
        return chosen, use_overflow
    except Exception as exc:
        print(f"macos runner selection: fallback to default ({type(exc).__name__})")
        emit_output(DEFAULT_RUNS_ON, False, github_output)
        return DEFAULT_RUNS_ON, False


def main() -> int:
    """Entry point reading GitHub Actions environment variables."""
    try:
        enabled = (os.environ.get("OVERFLOW_ENABLED") or "").strip().lower() == "true"
        overflow_runner = (os.environ.get("OVERFLOW_RUNNER") or "").strip()
        max_active = int((os.environ.get("OVERFLOW_MAX_ACTIVE") or "3").strip() or "3")
        app_id = (os.environ.get("APP_ID") or "").strip()
        install_id = (os.environ.get("INSTALL_ID") or "").strip()
        app_key = (os.environ.get("APP_KEY") or "").strip()
        org = (os.environ.get("ORG") or "").strip()
        repos_raw = (os.environ.get("OVERFLOW_REPOS") or "").strip()
        current_repo = (os.environ.get("CURRENT_REPO") or "").strip()
        scan_timeout = float((os.environ.get("OVERFLOW_SCAN_TIMEOUT_SECONDS") or str(SCAN_TIMEOUT_SECONDS)).strip())

        if not (app_id and install_id and app_key):
            print("macos runner selection: overflow disabled or unconfigured -> default")
            emit_output(DEFAULT_RUNS_ON, False)
            return 0

        raw_repos = [repo.strip() for repo in repos_raw.split(",") if repo.strip()]
        if not raw_repos and current_repo:
            raw_repos = [current_repo]
        repos = list(dict.fromkeys(raw_repos))

        select_runner(
            enabled=enabled,
            overflow_runner=overflow_runner,
            max_active=max_active,
            org=org,
            repos=repos,
            get_token_fn=lambda timeout: fetch_installation_token(app_id, install_id, app_key, timeout=timeout),
            get_json_fn=gh_get_json,
            scan_timeout_seconds=scan_timeout,
        )
        return 0
    except Exception as exc:
        print(f"macos runner selection: fallback to default ({type(exc).__name__})")
        emit_output(DEFAULT_RUNS_ON, False)
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
