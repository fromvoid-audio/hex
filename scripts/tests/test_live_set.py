"""A profile is useful only if all required workloads actually ran."""
from pathlib import Path
import os
import runpy
import subprocess
import sys
import tempfile
import unittest

load = runpy.run_path(str(Path(__file__).resolve().parents[1] / "live_set.py"))
PROFILE = """test mix::live_set_thousand_scenes ... live_set rate=44100 frames=128 scenes=1000 blocks=21533 first_ns=100 p50_ns=25 p99_ns=60 p999_ns=92 max_ns=115 budget_ns=2902494 misses=0
live_peak rate=44100 frame=128 wall_ns=115 begin_ns=12 render_ns=97 finish_ns=6 cpu_ns=102 page_ins=0 wait_ns=0
live_queue rate=44100 midi_peak=2 midi_capacity=33792 output_peak=1 output_capacity=512
live_storage rate=44100 routes_peak=24 starved_callbacks=0 pages=4 page_bytes=131072 retained_bytes=1215264 construction_bytes=1248584
live_set rate=48000 frames=64 scenes=1000 blocks=46875 first_ns=78 p50_ns=30 p99_ns=64 p999_ns=91 max_ns=110 budget_ns=1333333 misses=0
live_peak rate=48000 frame=128 wall_ns=110 begin_ns=8 render_ns=95 finish_ns=7 cpu_ns=108 page_ins=1 wait_ns=0
live_queue rate=48000 midi_peak=2 midi_capacity=33792 output_peak=1 output_capacity=512
live_storage rate=48000 routes_peak=24 starved_callbacks=0 pages=4 page_bytes=131072 retained_bytes=1215264 construction_bytes=1248584
ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 80 filtered out; finished in 1.53s
"""


class LiveSetTests(unittest.TestCase):
    def test_two_distinct_profiles_and_no_lost_evidence(self):
        check = load["profiles"]
        self.assertEqual([row["rate"] for row in check(PROFILE)], [44100, 48000])
        for old, new in [
            ("scenes=1000", "scenes=999"), ("blocks=46875", "blocks=46874"),
            ("rate=48000", "rate=44100"), ("p999_ns=91", "p999_ns=111"),
            ("misses=0", "misses=1"), ("max_ns=110", "max_ns=1333334"),
            ("routes_peak=24", "routes_peak=23"), ("pages=4", "pages=0"),
            ("starved_callbacks=0", "starved_callbacks=1"), ("midi_peak=2", "midi_peak=33793"),
            ("output_peak=1", "output_peak=0"), ("live_storage", "missing"),
            ("budget_ns=1333333", "budget_ns=9999999"),
            ("frames=128", ""), ("live_queue rate=48000", "live_queue rate=48000 frames=64"),
            ("pages=4", "pages=4 pages=4"), ("first_ns=100", "first_ns=0"),
            ("page_bytes=131072", "page_bytes=0"), ("midi_capacity=33792", ""),
            ("retained_bytes=1215264", "retained_bytes=2000000"),
        ]:
            with self.subTest(field=old), self.assertRaises(ValueError):
                check(PROFILE.replace(old, new, 1))
        with self.assertRaises(ValueError):
            check(PROFILE + PROFILE)

    def test_peak_frame_covers_the_whole_callback_and_all_misses_are_visible(self):
        check = load["profiles"]
        for old, new in [
            ("live_peak", "missing"), ("frame=128", "frame=1"),
            ("frame=128", "frame=0"), ("frame=128", "frame=2756352"),
            ("cpu_ns=102", ""), ("page_ins=0", ""), ("wait_ns=0", "wait_ns=9"),
            ("render_ns=97", "render_ns=95"), ("wall_ns=110", "wall_ns=111"),
        ]:
            with self.subTest(field=old, replacement=new), self.assertRaises(ValueError):
                check(PROFILE.replace(old, new, 1))
        with self.assertRaises(ValueError):
            check(PROFILE + "live_late rate=44100 frame=128 wall_ns=3000000\n")

    @unittest.skipUnless(hasattr(os, "wait4"), "the native profile needs process accounting")
    def test_child_usage_and_faults_are_collected_even_on_test_failure(self):
        measure = load["measure"]
        with tempfile.TemporaryDirectory() as folder:
            for status in (0, 7):
                path = Path(folder) / f"{status}.log"
                command = [sys.executable, "-c", f"print('result'); raise SystemExit({status})"]
                record = {}
                if status:
                    with self.assertRaises(subprocess.CalledProcessError) as failed:
                        measure(command, path, os.environ, record)
                    self.assertEqual(failed.exception.returncode, status)
                else:
                    measure(command, path, os.environ, record)
                self.assertEqual(path.read_text().strip(), "result")
                self.assertGreater(record["peak_resident_bytes"], 0)
                self.assertGreaterEqual(record["major_faults"], 0)
                self.assertGreaterEqual(record["minor_faults"], 0)

    @unittest.skipUnless(hasattr(os, "wait4"), "Unix process accounting")
    def test_failed_standalone_profile_keeps_each_late_block(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "failed.log"
            report = {}
            rows = (
                "live_late frame=128 wall_ns=3200000",
                "live_late frame=256 wall_ns=3199000",
                "live_peak frame=128 wall_ns=3200000",
            )
            trace = "\n".join(rows)
            command = [sys.executable, "-c", f"print({trace!r}); raise SystemExit(101)"]
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                load["measure"](command, log, os.environ, report)
            self.assertEqual(failure.exception.returncode, 101)
            self.assertEqual([r["frame"] for r in report["late_callbacks"]], [128, 256])
            self.assertEqual(report["peak_callbacks"][0], report["late_callbacks"][0])
            self.assertGreaterEqual(report["involuntary_switches"], 0)
            self.assertEqual(len(report["load_before"]), 3)
            self.assertEqual(len(report["load_after"]), 3)

    def test_worker_waits_are_independent_from_callback_timing(self):
        log = "\n".join(line for line in PROFILE.splitlines() if "live_set rate=" in line or "live_peak rate=" in line)
        log = log.replace("wait_ns=0", "wait_ns=500")
        log += """
live_worker rate=44100 calls=21533 wait_p50_ns=120 wait_p99_ns=150 wait_max_ns=3100000
live_worker rate=48000 calls=46875 wait_p50_ns=100 wait_p99_ns=300 wait_max_ns=700
"""
        check = load["profiles"]
        measured = check(log, hosted=True)
        self.assertEqual(measured[0]["wait_max_ns"], 3100000)
        for old, new in [
            ("wait_max_ns=3100000", "wait_max_ns=10020000"),
            ("calls=21533", "calls=21532"), ("wait_max_ns=700", "wait_max_ns=100"),
            ("wait_ns=500", "wait_ns=3300000"), ("wait_p99_ns=300", ""), ("live_worker", "missing"), ("misses=0", "misses=1"),
        ]:
            with self.subTest(field=old), self.assertRaises(ValueError):
                check(log.replace(old, new, 1), hosted=True)

    def test_continuous_delivery_needs_every_block_and_no_hidden_gaps(self):
        log = """live_delivery rate=44100 frames=128 blocks=344 bridge=2 checked=343 late_starts=0 late_outputs=0 missing=0 concealed=0 max_ns=2500000
live_delivery rate=48000 frames=64 blocks=750 bridge=2 checked=749 late_starts=0 late_outputs=0 missing=0 concealed=0 max_ns=1000000
"""
        check = load["delivery"]
        self.assertEqual(len(check(log, hosted=True)), 2)
        clean = log.replace("bridge=2", "bridge=0").replace("checked=343", "checked=344").replace("checked=749", "checked=750")
        self.assertEqual(len(check(clean, hosted=False)), 2)
        for old, new in [
            ("missing=0", "missing=1"), ("late_starts=0", "late_starts=1"),
            ("late_outputs=0", "late_outputs=1"), ("concealed=0", "concealed=1"),
            ("checked=343", "checked=342"), ("max_ns=2500000", "max_ns=2902495"),
            ("bridge=2", "bridge=3"), ("live_delivery", "incomplete"),
            ("frames=64", "frames=128"), ("blocks=750", "blocks=749"),
        ]:
            with self.subTest(field=old), self.assertRaises(ValueError):
                check(log.replace(old, new, 1), hosted=True)

    def test_independent_failures_keep_all_diagnostics_and_fail_the_run(self):
        executed = []

        def run(name, binary, groups, ignored=False):
            executed.append(name)
            if name in ("first", "hosted"):
                raise ValueError(f"{name} incomplete")

        binaries = {name: name for name in ("audio", "hosted", "mixed_worker", "session", "ui")}
        with self.assertRaisesRegex(ValueError, "first incomplete.*hosted incomplete"):
            load["exercise"](binaries, run)
        self.assertEqual(executed, ["first", "repeat", "rapid", "playback", "faults",
                                    "hosted", "mixed_worker", "paced_native", "paced_worker", "history", "editor",
                                    "prepared_native", "prepared_worker"])

    def test_read_ahead_stops_at_eof_or_the_desktop_limit(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "image"
            for size in (0, 1_048_579, 128 * 1024**2 + 1):
                with path.open("wb") as file:
                    file.truncate(size)
                self.assertEqual(load["read_ahead"](path), min(size, 128 * 1024**2))

    def test_prepared_runs_keep_the_original_workloads_and_gate(self):
        runs = {}

        def run(name, binary, groups, ignored=False):
            runs[name] = (binary, groups, ignored)
            if name == "prepared_native":
                raise ValueError("late callback")

        binaries = {name: name for name in ("audio", "hosted", "mixed_worker", "session", "ui")}
        with self.assertRaisesRegex(ValueError, "prepared_native failed.*late callback"):
            load["exercise"](binaries, run)
        self.assertEqual(runs["prepared_native"], runs["first"])
        self.assertEqual(runs["prepared_worker"], runs["mixed_worker"])

    def test_a_filter_cannot_disappear_behind_a_different_success(self):
        check = load["completed"]
        self.assertEqual(check(PROFILE, ["mix::live_set"]), 1)
        for text, groups in [
            (PROFILE, ["mix::live_set", "missing"]),
            (PROFILE.replace("1 passed", "2 passed"), ["mix::"]),
            (PROFILE.replace("0 ignored", "1 ignored"), ["mix::"]),
            (PROFILE.replace("0 failed", "1 failed"), ["mix::"]),
            (PROFILE.replace(" ... ", " "), ["mix::"]),
        ]:
            with self.assertRaises(ValueError):
                check(text, groups)


if __name__ == "__main__":
    unittest.main()
