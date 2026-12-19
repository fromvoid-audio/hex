"""Portable quick checks must fail closed on contention, errors or stale inputs."""
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from hex_ci.steps import QUICK_STEPS, Step


class PreflightTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.git("init", "--quiet")
        self.git("-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "base", "--allow-empty")
        with patch.dict(sys.modules, {"fcntl": None}):
            self.run_checks = runpy.run_path(str(SCRIPTS / "portable-preflight.py"))["run_checks"]

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def test_runs_every_quick_step_with_current_python_and_exact_head(self):
        real = subprocess.run
        with patch("subprocess.run") as run:
            def invoke(argv, **kwargs):
                if argv[0] == "git":
                    return real(argv, **kwargs)
                return subprocess.CompletedProcess(argv, 0)
            run.side_effect = invoke
            self.assertEqual(self.run_checks(self.root), self.git("rev-parse", "HEAD"))
        commands = [list(call.args[0]) for call in run.call_args_list if call.args[0][0] != "git"]
        expected = [[sys.executable, *s.argv[1:]] if s.argv[0] == "python3" else list(s.argv)
                    for s in QUICK_STEPS]
        self.assertEqual(commands, expected)

    def test_failed_guard_releases_lock_and_dirty_input_refuses(self):
        bad = Step("bad", ("python3", "-c", "raise SystemExit(17)"))
        with self.assertRaises(subprocess.CalledProcessError) as error:
            self.run_checks(self.root, (bad,))
        self.assertEqual(error.exception.returncode, 17)
        write = Step("write", ("python3", "-c", "open('new-file', 'w').close()"))
        with self.assertRaisesRegex(RuntimeError, "dirty"):
            self.run_checks(self.root, (write,))
        with self.assertRaisesRegex(RuntimeError, "dirty"):
            self.run_checks(self.root, (bad,))

    def test_moving_to_a_different_clean_commit_invalidates_the_result(self):
        move = Step("move", ("git", "-c", "user.name=fixture", "-c",
                             "user.email=fixture@example.invalid", "commit", "-qm",
                             "changed", "--allow-empty"))
        with self.assertRaisesRegex(RuntimeError, "HEAD changed"):
            self.run_checks(self.root, (move,))

    def test_concurrent_preflight_refuses_before_running_a_guard(self):
        attempt = """
import sys, runpy, pathlib
sys.path.insert(0, sys.argv[1])
run = runpy.run_path(sys.argv[2])['run_checks']
try:
    run(pathlib.Path.cwd(), ())
except RuntimeError as error:
    if 'already running' in str(error):
        sys.exit(29)
    raise
"""
        nested = Step("nested", ("python3", "-c", attempt, str(SCRIPTS),
                                 str(SCRIPTS / "portable-preflight.py")))
        with self.assertRaises(subprocess.CalledProcessError) as error:
            self.run_checks(self.root, (nested,))
        self.assertEqual(error.exception.returncode, 29)
