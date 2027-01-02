"""Regression checks for false-green headless playback runs."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import runpy
import unittest

suite = runpy.run_path(str(Path(__file__).resolve().parents[1] / "playback_stress.py"))
PROFILE = """dense_playback rate=44100 block=128 vst3_quantum=256 worker_blocks=320 degraded_devices=[] misses=0 late_starts=0 late_deliveries=0 p99_ns=100 max_ns=150 budget_ns=200
session_finished elapsed_nanos=100 failed=false statistics=LogStatistics { queue_full: 0, closed: 0, truncated: 0, write_failed: 0, abandoned: 0 }
test result: ok. 1 passed; 0 failed; 0 ignored; 4 filtered out
"""


class PlaybackStressTests(unittest.TestCase):
    def test_isolated_overruns_remain_visible(self):
        report = io.StringIO()
        with redirect_stdout(report), self.assertRaisesRegex(ValueError, "render misses=1"):
            suite["check_profile"](PROFILE.replace("misses=0", "misses=1"), 128)
        with redirect_stdout(report), self.assertRaisesRegex(ValueError, "late starts=1"):
            suite["check_profile"](PROFILE.replace("late_starts=0", "late_starts=1"), 128)
        with redirect_stdout(report), self.assertRaisesRegex(ValueError, "late deliveries=1"):
            suite["check_profile"](PROFILE.replace("late_deliveries=0", "late_deliveries=1"), 128)

    def test_false_green_profiles_are_rejected(self):
        for old, new in [("1 passed", "0 passed"), ("block=128", "block=256"),
                         ("failed=false", "failed=true"), ("queue_full: 0", "queue_full: 1"),
                         ("p99_ns=100", "p99_ns=210"), ("[]", "[73]"),
                         ("max_ns=150", "max_ns=201"), ("late_deliveries=0", ""),
                         ("session_finished", "stage=concealed_output\nsession_finished")]:
            with self.subTest(new=new), redirect_stdout(io.StringIO()), self.assertRaises(ValueError):
                suite["check_profile"](PROFILE.replace(old, new), 128)

    def test_stage_profiles_keep_deadlines_and_compare_audio(self):
        stage = ("dense_cpu samples=512 cpu_p99_ns=83 cpu_max_ns=105 callback_allocations=0\n"
                 + PROFILE.replace("block=128", "block=64 tracks=48 vst3=16 samples=512 "
                                   "pcm=64173b95659a4640"))
        with redirect_stdout(io.StringIO()):
            observed = {}
            check = suite["check_switch_profile"]
            check(stage, "before", observed)
            check(stage.split("\n", 1)[1], "deadline", observed)
            check(stage, "after", observed)
            for old, new in [("dense_cpu", "missing_cpu"), ("samples=512", "samples=0"),
                             ("callback_allocations=0", "callback_allocations=1"),
                             ("cpu_p99_ns=83", "cpu_p99_ns=0"), ("pcm=64", "pcm=65"),
                             ("p99_ns=100", "p99_ns=210"), ("vst3=16", "vst3=12")]:
                with self.subTest(old=old), self.assertRaises(ValueError):
                    check(stage.replace(old, new, 1), "after", observed.copy())
