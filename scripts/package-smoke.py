#!/usr/bin/env python3
"""Prove that the archive made by `cargo xtask package` unpacks and starts.

Checks SHA256SUMS, unpacks into a new temporary directory outside the checkout,
starts the packaged daemon on its own endpoint and database, reaches it with the
packaged command line, stops it, and fails if any packaged process survives.
Every wait has a limit. The app window is not started.
"""

import hashlib
import json
import os
import secrets
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
WINDOWS = os.name == "nt"
EXE = ".exe" if WINDOWS else ""

START_LIMIT = 30.0
STOP_LIMIT = 30.0
EXIT_LIMIT = 10.0
CALL_LIMIT = 10.0
LIST_LIMIT = 30.0
POLL = 0.2


class SmokeError(Exception):
    """A check failed."""


def verified_archive() -> Path:
    """Return the one built archive, after matching it against SHA256SUMS."""
    target = Path(os.environ.get("CARGO_TARGET_DIR") or REPO / "target")
    sums = sorted((target / "package").glob("termoth-*/SHA256SUMS"))
    if len(sums) != 1:
        raise SmokeError(f"expected one package, found {len(sums)}; run cargo xtask package")
    lines = sums[0].read_text(encoding="utf-8").splitlines()
    if len(lines) != 1:
        raise SmokeError(f"expected one line in SHA256SUMS, found {len(lines)}")
    expected, _, name = lines[0].partition("  ")
    if not name or Path(name).name != name:
        raise SmokeError("SHA256SUMS does not name a file next to it")
    archive = sums[0].parent / name
    with archive.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    if actual != expected:
        raise SmokeError(f"{name}: digest is {actual}, SHA256SUMS says {expected}")
    print(f"checksum ok: {name} ({archive.stat().st_size} bytes)")
    return archive


def unpack(archive: Path, into: Path) -> Path:
    """Unpack the archive and return its single top folder."""
    into.mkdir()
    if archive.name.endswith(".zip"):
        with zipfile.ZipFile(archive) as package:
            package.extractall(into)
    else:
        with tarfile.open(archive, "r:gz") as package:
            package.extractall(into, filter="data")
    entries = list(into.iterdir())
    if len(entries) != 1 or not entries[0].is_dir():
        raise SmokeError("the archive does not have a single top folder")
    return entries[0]


def binaries(root: Path) -> tuple[Path, Path]:
    """Return the packaged daemon and command line."""
    if sys.platform == "darwin":
        contents = root / "Termoth.app" / "Contents"
        daemon, cli = contents / "MacOS" / "termothd", contents / "Resources" / "bin" / "termoth"
    elif WINDOWS:
        daemon, cli = root / "termothd.exe", root / "termoth.exe"
    else:
        daemon, cli = root / "bin" / "termothd", root / "bin" / "termoth"
    for binary in (daemon, cli):
        if not binary.is_file():
            raise SmokeError(f"missing from the package: {binary.relative_to(root)}")
    return daemon, cli


def ctl(cli: Path, endpoint: str, action: str) -> subprocess.CompletedProcess[str]:
    """Run one bounded command line call against the daemon."""
    return subprocess.run(
        [cli, "ctl", "--socket", endpoint, "--json", action],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=CALL_LIMIT,
        check=False,
    )


def accepted(result: subprocess.CompletedProcess[str]) -> bool:
    """Tell whether a call succeeded and the daemon answered ok."""
    if result.returncode != 0:
        return False
    try:
        return json.loads(result.stdout).get("ok") is True
    except (json.JSONDecodeError, AttributeError):
        return False


def wait_until_reached(daemon: subprocess.Popen[bytes], cli: Path, endpoint: str) -> None:
    """Ping until the daemon answers; stop early if it exits."""
    deadline = time.monotonic() + START_LIMIT
    last = "no call finished"
    while time.monotonic() < deadline:
        if daemon.poll() is not None:
            raise SmokeError(f"the daemon exited with {daemon.returncode} before answering")
        try:
            result = ctl(cli, endpoint, "ping")
        except subprocess.TimeoutExpired:
            last = "ping timed out"
        else:
            if accepted(result):
                print(f"daemon reached: {' '.join(result.stdout.split())}")
                return
            last = f"exit {result.returncode}: {result.stderr.strip() or result.stdout.strip()}"
        time.sleep(POLL)
    raise SmokeError(f"the daemon did not answer within {START_LIMIT:.0f} s; last ping: {last}")


def packaged_processes(root: Path) -> list[str]:
    """List running processes that were started from the unpacked package."""
    if WINDOWS:
        script = (
            "$ErrorActionPreference = 'Stop'; "
            "Get-CimInstance Win32_Process | Where-Object ExecutablePath | "
            "ForEach-Object { \"$($_.ProcessId) $($_.ExecutablePath)\" }"
        )
        command = ["pwsh", "-NoProfile", "-NonInteractive", "-Command", script]
    else:
        command = ["ps", "-axww", "-o", "pid=,args="]
    listing = subprocess.run(
        command,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=LIST_LIMIT,
        check=True,
    ).stdout
    needle = str(root).casefold()
    return [line.strip() for line in listing.splitlines() if needle in line.casefold()]


def wait_until_gone(root: Path) -> None:
    """Fail if a process from the package is still running after the limit."""
    deadline = time.monotonic() + EXIT_LIMIT
    while left := packaged_processes(root):
        if time.monotonic() >= deadline:
            raise SmokeError("left behind after shutdown: " + "; ".join(left))
        time.sleep(POLL)


def run(work: Path) -> None:
    """Run every check inside the work directory."""
    root = unpack(verified_archive(), work / "unpacked")
    daemon_path, cli = binaries(root)

    if WINDOWS:
        endpoint = f"termoth-smoke-{secrets.token_hex(8)}"
    else:
        (work / "run").mkdir(mode=0o700)
        endpoint = str(work / "run" / "d.sock")
    (work / "data").mkdir(mode=0o700)
    database = work / "data" / "state.db"
    log_path = work / "daemon.log"

    with log_path.open("wb") as log:
        daemon = subprocess.Popen(
            [daemon_path, "--socket", endpoint, "--db", database],
            cwd=work,
            # Keeps the daemon away from a real peer bus when run on a workstation.
            env={**os.environ, "MTHOP_HOME": str(work / "no-peer-bus")},
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    try:
        wait_until_reached(daemon, cli, endpoint)
        if not database.is_file():
            raise SmokeError("the daemon did not create the database it was given")
        # Without this, an empty list after shutdown would prove nothing.
        if not packaged_processes(root):
            raise SmokeError("the process list does not show the running daemon")

        result = ctl(cli, endpoint, "shutdown")
        if not accepted(result):
            raise SmokeError(f"shutdown failed with {result.returncode}: {result.stderr.strip()}")
        code = daemon.wait(timeout=STOP_LIMIT)
        if code != 0:
            raise SmokeError(f"the daemon stopped with exit code {code}")
        if not WINDOWS and os.path.lexists(endpoint):
            raise SmokeError("the daemon left its socket behind")
        wait_until_gone(root)
        print("daemon stopped cleanly, no process left behind")
    except (SmokeError, subprocess.SubprocessError):
        print("--- daemon log ---", file=sys.stderr)
        print(log_path.read_text(encoding="utf-8", errors="replace"), file=sys.stderr)
        raise
    finally:
        if daemon.poll() is None:
            daemon.kill()
            daemon.wait(timeout=EXIT_LIMIT)


def main() -> int:
    """Create the work directory, run the checks and remove it."""
    base = Path(os.environ.get("RUNNER_TEMP") or tempfile.gettempdir()).resolve()
    if base.is_relative_to(REPO):
        print("package smoke failed: the temporary directory is in the checkout", file=sys.stderr)
        return 1
    work = Path(tempfile.mkdtemp(prefix="termoth-smoke-", dir=base))
    try:
        run(work)
    except (SmokeError, subprocess.SubprocessError, OSError) as error:
        print(f"package smoke failed: {error}", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print("package smoke passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
