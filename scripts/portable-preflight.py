"""Run source guards only, without requiring the POSIX build and release runner."""
from pathlib import Path
import os
import subprocess
import sys

from hex_ci.steps import QUICK_STEPS


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root).strip()


def clean_head(root):
    if git(root, "status", "--porcelain", "--untracked-files=normal"):
        raise RuntimeError("dirty checkout, source preflight requires a clean commit")
    return git(root, "rev-parse", "--verify", "HEAD").decode("ascii")


def run_checks(root, steps=QUICK_STEPS):
    metadata = Path(os.fsdecode(git(root, "rev-parse", "--absolute-git-dir")))
    # A stable per-worktree file keeps competing processes on the same lock.
    # Closing its descriptor releases the OS lock even after a failed guard.
    with (metadata / "hex-preflight.lock").open("a+b") as lock:
        try:
            if os.name == "nt":
                import msvcrt
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except (BlockingIOError, PermissionError) as error:
            raise RuntimeError("preflight already running or lock denied") from error
        head = clean_head(root)
        for step in steps:
            print(step.step_id, flush=True)
            command = list(step.argv)
            if command[0] == "python3":
                command[0] = sys.executable
            subprocess.run(command, cwd=root, env={**os.environ, "PYTHONUTF8": "1"}, check=True)
        if clean_head(root) != head:
            raise RuntimeError("HEAD changed during source preflight")
        return head


if __name__ == "__main__":
    try:
        source = run_checks(Path(__file__).resolve().parents[1])
    except (OSError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(f"preflight failed: {error}")
    print(f"source preflight passed at {source}")
