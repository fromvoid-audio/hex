"""Regression checks for false-green headless playback runs."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import runpy
import unittest

suite = runpy.run_path(str(Path(__file__).resolve().parents[1] / "playback_stress.py"))
PROFILE = """dense_playback rate=44100 block=128 vst3_quantum=256 worker_blocks=320 degraded_devices=[] misses=0 late_starts=0 p99_ns=100 budget_ns=200
session_finished elapsed_nanos=100 failed=false statistics=LogStatistics { queue_full: 0, closed: 0, truncated: 0, write_failed: 0, abandoned: 0 }
test result: ok. 1 passed; 0 failed; 0 ignored; 4 filtered out
"""


class PlaybackStressTests(unittest.TestCase):
    def test_isolated_overruns_remain_visible(self):
        report = io.StringIO()
        with redirect_stdout(report):
            suite["check_profile"](PROFILE.replace("misses=0", "misses=1"), 128)
        self.assertIn("render misses=1", report.getvalue())

    def test_false_green_profiles_are_rejected(self):
        for old, new in [("1 passed", "0 passed"), ("block=128", "block=256"),
                         ("failed=false", "failed=true"), ("queue_full: 0", "queue_full: 1"),
                         ("p99_ns=100", "p99_ns=210"), ("[]", "[73]"),
                         ("session_finished", "stage=concealed_output\nsession_finished")]:
            with self.subTest(new=new), redirect_stdout(io.StringIO()), self.assertRaises(ValueError):
                suite["check_profile"](PROFILE.replace(old, new), 128)
