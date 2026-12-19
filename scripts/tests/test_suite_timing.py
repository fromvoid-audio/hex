"""Contract checks for the three-run Nextest timing audit."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("suite_timing", Path(__file__).resolve().parents[1] / "suite_timing.py")
timing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(timing)


class TimingTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.paths = [Path(temp.name) / f"{n}.xml" for n in range(3)]
        for path, seconds in zip(self.paths, (0.25, 0.1, 0.5)):
            self.write(path, seconds)

    def write(self, path, seconds, name="check", extra=""):
        path.write_text(
            f'<testsuites tests="1" failures="0" errors="0" time="1" uuid="{path.stem}">'
            f'<testsuite name="owner"><testcase classname="owner" name="{name}" '
            f'time="{seconds}">{extra}</testcase></testsuite></testsuites>'
        )

    def test_orders_samples_and_keeps_equal_names_in_distinct_binaries(self):
        for path in self.paths:
            path.write_text(path.read_text().replace('tests="1"', 'tests="2"').replace(
                '</testsuites>', '<testsuite name="other"><testcase classname="other" '
                'name="check" time="0.1"/></testsuite></testsuites>'))
        samples = timing.samples(self.paths)
        self.assertEqual(samples[("owner", "check")], [0.25, 0.1, 0.5])
        self.assertEqual(samples[("other", "check")], [0.1] * 3)
        self.assertEqual(timing.p95(range(1, 21)), 19)
        self.assertEqual(timing.p95(samples[("owner", "check")]), 0.5)

    def test_empty_changed_or_reused_runs_are_not_three_measurements(self):
        with self.assertRaises(ValueError):
            timing.samples([self.paths[0]] * 3)
        self.write(self.paths[2], 0.2, name="other")
        with self.assertRaises(ValueError):
            timing.samples(self.paths)
        self.paths[2].write_text('<testsuites tests="0" failures="0" errors="0" uuid="empty"/>')
        with self.assertRaises(ValueError):
            timing.samples(self.paths)

    def test_invalid_times_and_unsuccessful_cases_are_refused(self):
        for duration in ["NaN", "inf", "-0.1"]:
            with self.subTest(duration=duration), self.assertRaises(ValueError):
                self.write(self.paths[1], duration)
                timing.samples(self.paths)
        for tag in ["skipped", "failure", "error", "flakyFailure", "rerunFailure"]:
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                self.write(self.paths[1], 0.1, extra=f"<{tag}/>")
                timing.samples(self.paths)

    def test_duplicate_identity_is_refused_even_when_counts_match(self):
        for path in self.paths:
            xml = path.read_text().replace('tests="1"', 'tests="2"')
            path.write_text(xml.replace('</testsuite>', '<testcase classname="owner" '
                                        'name="check" time="0.1"/></testsuite>'))
        with self.assertRaises(ValueError):
            timing.samples(self.paths)
