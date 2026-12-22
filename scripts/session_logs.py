"""Summarize retained Hex session logs for stability audits.

Run python3 scripts/session_logs.py ~/Library/Logs/hex on the originating Mac.
A PID can be reused. Confirm forced termination with independent process or
OS evidence. An absent finish marker alone cannot establish a crash.
"""
import argparse
import os
from pathlib import Path
import re

SESSION = re.compile(r"(session-\d+-([1-9]\d*))(?:\.[1-9]\d*)?\.log")
TAIL_BYTES = 64 * 1024


def process_present(pid):
    # Signal zero probes existence on POSIX. It is unsafe on Windows.
    if os.name != "posix" or pid > 2**31 - 1:
        return None
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except (OSError, OverflowError):
        return None
    return True


def classify(path, pid_present):
    try:
        with path.open("rb") as stream:
            header = stream.readline(4096).split(b" context=", 1)[0].split()
            if header[:1] != [b"session_started"] or b"session=" + path.stem.encode() not in header:
                return "unverified header"
            size = stream.seek(0, os.SEEK_END)
            stream.seek(max(0, size - TAIL_BYTES))
            tail = stream.read(TAIL_BYTES)
    except FileNotFoundError:
        return "active segment missing"
    except OSError:
        return "unreadable"

    lines = tail.split(b"\n")
    if size > TAIL_BYTES:
        lines = lines[1:]  # The first line may begin outside this window.
    for line in reversed(lines[:-1]):
        if not line.startswith((b"session_finished ", b"diagnostics_loss ")):
            continue
        fields = line.partition(b" failure=")[0]
        if re.search(rb"\bwrite_failed: [1-9]\d*\b", fields):
            return "log write failure"
        if b"failed=true" in fields.split():
            return "logger reported failure"
        if line.startswith(b"session_finished ") and b"failed=false" in fields.split():
            return "finished"

    if pid_present is None:
        return "process unknown"
    if pid_present:
        return "pid present"
    if not tail.endswith(b"\n"):
        return "incomplete tail"
    return "unfinished, cause unknown"


def audit(directory, pid_present=process_present):
    sessions = {}
    for path in directory.iterdir():
        match = SESSION.fullmatch(path.name)
        if match and not path.is_symlink() and path.is_file():
            sessions[match[1]] = int(match[2])
    results = {}
    for stem, pid in sorted(sessions.items()):
        path = directory / f"{stem}.log"
        if path.is_symlink() or not path.is_file():
            results[stem] = "active segment missing"
        else:
            results[stem] = classify(path, pid_present(pid))
    return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    for session, status in audit(parser.parse_args().directory).items():
        print(f"{session}\t{status}")
