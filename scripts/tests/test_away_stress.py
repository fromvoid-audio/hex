"""Only runner behavior belongs in merge CI. Never build or launch Hex here."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

with patch.object(sys, "path", [str(Path(__file__).resolve().parents[1]), *sys.path]):
    import away_stress


class AwayStressTests(unittest.TestCase):
    def test_integration_targets_require_features_and_nonempty_execution(self):
        with patch.object(away_stress, "build", side_effect=lambda pkg, name, *a, **kw: name) as build:
            cases = away_stress.workloads("scratch")
        for package, target, features in (
            ("hex-export", "compensated", "instrument-test-support"),
            ("hex-export", "prepared_mutable", "instrument-test-support"),
            ("hex-session", "automation_take_density", ""),
            ("hex-audio", "gain_recording_native", "allocation-probe,stream-test-support"),
            ("hex-audio", "stream_pressure_boundary", "allocation-probe,stream-test-support"),
            ("hex-audio", "stream_publication", "allocation-probe,stream-test-support"),
            ("hex-stream", "read_fault_gate", "test-support,allocation-probe"),
            ("hex-stream", "worker_runtime", "test-support,allocation-probe"),
            ("hex-stream", "warped_streaming", "test-support,allocation-probe"),
            ("hex-stream", "callback_allocations", "test-support,allocation-probe"),
        ):
            build.assert_any_call(package, target, features)
            check = next(check for command, check in cases if command == [target, "--test-threads=1"])
            check("test result: ok. 10 passed; 0 failed; 0 ignored;")
            with self.assertRaises(ValueError):
                check("test result: ok. 0 passed; 0 failed; 0 ignored;")
            with self.assertRaises(ValueError):
                check("test result: ok. 1 passed; 0 failed; 1 ignored;")

    def test_native_groups_reject_missing_or_ignored_workloads(self):
        with patch.object(away_stress, "build", return_value="native"):
            groups = away_stress.native_workloads()
        self.assertEqual(len(groups), 2)
        for command, check in groups:
            self.assertIn("--exact", command)
            count = 3 if "--ignored" in command else 17
            check(f"test result: ok. {count} passed; 0 failed; 0 ignored;")
            with self.assertRaises(ValueError):
                check(f"test result: ok. {count - 1} passed; 0 failed; 0 ignored;")
            with self.assertRaises(ValueError):
                check(f"test result: ok. {count} passed; 0 failed; 1 ignored;")

    def test_long_turnover_requires_sustained_pcm_and_buffer_return(self):
        with patch.object(away_stress, "build", side_effect=lambda pkg, name, *a, **kw: name):
            cases = away_stress.workloads("scratch")
        check = next(check for command, check in cases
                     if command == ["profile_active_turnover", "--sustained-long"])
        report = ("sources=100 source_frames=17000000 first_page=2048 pages_each=128 full_pcm=exact\n"
                  "shutdown_joined=true accounted_buffers=201/201")
        check(report)
        for field in ("sources=100", "source_frames=17000000", "first_page=2048",
                      "pages_each=128", "full_pcm=exact",
                      "shutdown_joined=true", "accounted_buffers=201/201"):
            with self.subTest(field=field), self.assertRaises(ValueError):
                check(report.replace(field, field.split("=")[0] + "=0"))
        with self.assertRaises(ValueError):
            check(report.replace("201/201", "200/201"))

    def test_browser_requires_both_final_results_even_when_timings_are_present(self):
        output = ("mode shared; 2 files; step 0 ms; output 48000 hz\n"
                  "0.001 s  Audition #0 cancelled\n0.002 s  Waveform #1 ready\n"
                  "0.003 s  Audition #1 ready\nlast selection time-to-audition: 0.003 s")
        away_stress.check_browser(output)
        for job in ("Waveform", "Audition"):
            with self.assertRaisesRegex(ValueError, job):
                away_stress.check_browser(output.replace(f"{job} #1 ready", f"{job} #1 cancelled"))

    def test_missing_workflow_is_not_green(self):
        output = "\n".join(f"test {name}::case ... ok" for name in
                           ("scene_editing", "bounce_fidelity", "project_recovery", "service"))
        away_stress.check_workflows(output)
        with self.assertRaisesRegex(ValueError, "bounce_fidelity"):
            away_stress.check_workflows(output.replace("bounce_fidelity", "other"))

    def test_repeat_and_stop_after_failed_round(self):
        ok = subprocess.CompletedProcess(["example"], 0, "ok")
        cases = [(["example"], None), (["other"], None)]
        for failure in (subprocess.TimeoutExpired(["example"], 25, output=b"stuck"),
                        subprocess.CompletedProcess(["example"], 1, "panic")):
            with self.subTest(failure=failure), patch.object(subprocess, "run") as run:
                run.side_effect = [ok, ok, failure, ok]
                log = io.StringIO()
                with redirect_stdout(log):
                    self.assertEqual(away_stress.run_rounds(cases, 3), 1)
                self.assertEqual(run.call_count, 4)
                self.assertIn("FAILED round=2", log.getvalue())
                self.assertIn("stuck" if isinstance(failure, Exception) else "panic", log.getvalue())

    def test_validation_failure_overrides_zero_exit(self):
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "")):
            with redirect_stdout(io.StringIO()):
                self.assertEqual(away_stress.run_rounds([(["soak"], away_stress.check_soak)], 1), 1)
