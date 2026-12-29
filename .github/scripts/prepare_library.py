"""Prepare a single read-only Cargo update on an isolated Actions checkout."""
import base64
import difflib
import hashlib
import os
from pathlib import Path
import re
import subprocess

# Manifest, expected keys (including patch tables), workspace lockfiles.
LAYOUT = {'par-rs': [('Cargo.toml', ['par-rs'], ['Cargo.lock'])],
 'zipfast': [('Cargo.toml', ['zipfast', 'zipview'], ['Cargo.lock'])]}
UNTRACKED = []
OWNER = "xbmc4lyfe"
SUFFIX = ""
SHA = r"[a-f0-9]{40}"
PACKAGE = (
    r'\[\[package\]\]|dependencies = \[|\]|(?:name|version|checksum) = "[a-zA-Z0-9.+_-]+"'
    r'| "[a-zA-Z0-9.+_ -]+",|source = "registry\+https://github\.com/rust-lang/crates.io-index"|'
)


def fetch(command, flags):
    """Classify failures without sending private Cargo diagnostics to logs."""
    try:
        subprocess.run(command + flags, check=True, capture_output=True)
    except subprocess.CalledProcessError as error:
        kinds = {
            b"failed to select a version": "dependency version conflict, check constraints",
            b"no matching package": "missing package, check package names and sources",
            b"failed to parse manifest": "invalid manifest, check the upstream revision",
            b"permission denied": "access denied, check dependency read access",
            b"authentication": "authentication failed, check dependency read access",
            b"no space left": "insufficient runner storage",
            b"timed out": "network timeout, check registry connectivity",
            b"failed to fetch": "source unavailable, check revision and read access",
            b"lock file": "lockfile mismatch, inspect workspace dependencies",
        }
        detail = (error.stderr or b"").lower()
        reason = next((v for k, v in kinds.items() if k in detail),
                      "inspect dependency resolution in a private environment")
        conflict = re.search(rb"failed to select a version for (?:the requirement )?`([a-z0-9_-]+)", detail)
        if conflict:
            reason += " (" + conflict[1].decode() + ")"
        phase = "locked offline verification" if flags else "online resolution"
        raise SystemExit(f"{command[-1]} Cargo {phase} failed ({error.returncode}): {reason}") from None


def prepare(library):
    layout = LAYOUT[library]
    url = f"https://github.com/{OWNER}/{library}{SUFFIX}"
    remote = f"https://github.com/Appz4Fun/{library}"
    reply = subprocess.check_output(
        ["git", "ls-remote", "--exit-code", remote, "refs/heads/main"],
        stderr=subprocess.DEVNULL, text=True,
    )
    revision, ref = reply.split()
    if ref != "refs/heads/main" or not re.fullmatch(SHA, revision):
        raise ValueError("Invalid upstream main")
    pin = re.compile(
        rf'^([a-z0-9-]+) = {{ git = "{re.escape(url)}", rev = "({SHA})"'
        r'[a-z0-9"=[\], -]+}$', re.MULTILINE,
    )
    source = rf'source = "git\+{re.escape(url)}\?rev={SHA}#{SHA}"'
    patch = []
    for manifest, keys, locks in layout:
        before = Path(manifest).read_text()
        matches = list(pin.finditer(before))
        if sorted(m[1] for m in matches) != sorted(keys) or len({m[2] for m in matches}) != 1:
            raise ValueError("Unexpected pin layout")
        Path(manifest).write_text(pin.sub(lambda m: m[0].replace(m[2], revision, 1), before))
        for lock in locks:
            root = str(Path(lock).with_name("Cargo.toml"))
            command = ["cargo", "+1.100.0", "fetch", "--manifest-path", root]
            # Atlas locked 1.5.2 before par-rs raised its minimum to 1.5.5.
            # Unlock only that package for the migration, never on later runs.
            if library == "par-rs" and 'name = "crc32fast"\nversion = "1.5.2"' in Path(lock).read_text():
                fetch(["cargo", "+1.100.0", "update", "-p", "crc32fast",
                       "--precise", "1.5.5", "--manifest-path", root], [])
            for flags in ([], ["--locked", "--offline"]):
                fetch(command, flags)
            sources = {line for line in Path(lock).read_text().splitlines()
                       if line.startswith(f'source = "git+{url}?')}
            if sources != {f'source = "git+{url}?rev={revision}#{revision}"'}:
                raise ValueError("Unexpected lockfile sources")

        for path in [manifest, *locks]:
            if path in UNTRACKED:
                continue  # A workspace may deliberately ignore its generated lock.
            original = subprocess.check_output(["git", "show", "HEAD:" + path], text=True)
            allowed = pin if path == manifest else source + "|" + PACKAGE
            diff = difflib.unified_diff(
                original.splitlines(True), Path(path).read_text().splitlines(True),
                "a/" + path, "b/" + path, n=0,
            )
            for index, line in enumerate(diff):
                if index >= 2 and line.startswith(("+", "-")):
                    if not re.fullmatch(allowed, line[1:].rstrip("\n")):
                        raise ValueError("Unexpected change, inspect manually")
                patch.append(line)
    data = "".join(patch).encode()
    # Check annotations remain available when log downloads are unavailable.
    prefix = "::notice::Candidate " if os.environ.get("GITHUB_ACTIONS") == "true" else ""
    print(prefix + library.upper() + "-PIN-V1", hashlib.sha256(data).hexdigest(),
          base64.b64encode(data).decode() or "-")


if __name__ == "__main__":
    prepare(os.environ["LIBRARY"])
