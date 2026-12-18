"""Small LLVM export fixtures for the production coverage report."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest


report = runpy.run_path(str(Path(__file__).resolve().parents[1] / "production_coverage.py"))


class ProductionCoverageTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def export(self, name, functions):
        path = self.root / name
        path.write_text(json.dumps({"data": [{"functions": [
            {"filenames": [str(self.root / file)], "name": symbol, "count": hits,
             "regions": [[line, 1, line, 7, count, 0, 0, 0]
                         for line, count in regions]}
            for file, symbol, hits, regions in functions
        ]}]}))
        return path

    def test_only_production_spans_count_once_across_symbols_and_profiles(self):
        src = "crates/hex-a/src/lib.rs"
        prod = self.export("production", [
            (src, "generic_a", 0, [(1, 0), (3, 0), (4, 0)]),
            (src, "generic_b", 0, [(1, 0), (3, 0)]),
            (src, "miss", 0, [(7, 0)]),
            ("third_party/a/src/lib.rs", "vendor", 0, [(9, 0)]),
            ("crates/hex-a/tests/check.rs", "test", 0, [(5, 0)]),
        ])
        default = self.export("default", [
            (src, "test_build_symbol", 2, [(1, 2), (3, 0)]),
            (src, "inline_test", 1, [(8, 1)]),
        ])
        gated = self.export("gated", [(src, "other", 1, [(1, 1), (3, 1)])])
        rows = list(report["measure"](self.root, [prod], [default, gated]))
        self.assertEqual(rows, [(src, 2, 1, 4, 2)])

    def test_empty_or_foreign_production_is_rejected(self):
        path = self.export("foreign", [("/other/crates/hex-a/src/lib.rs", "f", 1, [(1, 1)])])
        with self.assertRaisesRegex(ValueError, "no production"):
            list(report["measure"](self.root, [path], []))

    def test_missing_function_data_cannot_report_success(self):
        path = self.root / "summary"
        path.write_text('{"data":[{"files":[]}]}')
        with self.assertRaises(ValueError):
            list(report["measure"](self.root, [path], []))

    def test_foreign_profile_cannot_silently_report_zero_coverage(self):
        prod = self.export("production", [("crates/hex-a/src/lib.rs", "f", 0, [(1, 0)])])
        good = self.export("good", [("crates/hex-a/src/lib.rs", "f", 1, [(1, 1)])])
        bad = self.export("bad", [("/other/crates/hex-a/src/lib.rs", "f", 1, [(1, 1)])])
        with self.assertRaisesRegex(ValueError, "bad"):
            list(report["measure"](self.root, [prod], [good, bad]))
