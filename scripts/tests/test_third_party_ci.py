"""Contract tests for scripts/check-third-party.py excluded-crate CI coverage."""
from __future__ import annotations

import importlib.util
from pathlib import Path
import subprocess
import sys
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "check-third-party.py"
SPEC = importlib.util.spec_from_file_location("check_third_party", SCRIPT)
mod = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = mod
SPEC.loader.exec_module(mod)


class ThirdPartyCiCoverageTests(unittest.TestCase):
    def test_all_five_excluded_crates_have_clippy_and_test_or_provenance_checks(self):
        self.assertEqual(
            set(mod.EXCLUDED_CRATES),
            {"hex-shm-ring", "hex-device-abi", "mts-esp-master", "cpal", "gpui"},
        )
        macos_plan = mod.commands_for_crates(platform="darwin")
        by_crate: dict[str, set[str]] = {}
        for cmd in macos_plan:
            by_crate.setdefault(cmd.crate, set()).add(cmd.kind)
        for crate in ("hex-shm-ring", "hex-device-abi", "mts-esp-master"):
            self.assertEqual(by_crate[crate], {"test", "clippy"}, crate)
        self.assertEqual(by_crate["cpal"], {"provenance", "clippy", "test"})
        self.assertEqual(by_crate["gpui"], {"provenance", "clippy"})

        # Non-macOS skips macOS CoreAudio hardware-free regressions cleanly.
        linux_plan = mod.commands_for_crates(platform="linux")
        self.assertFalse(any(cmd.macos_only for cmd in linux_plan))

    def test_unknown_crate_raises_and_dry_run_cli_succeeds(self):
        with self.assertRaises(ValueError):
            mod.commands_for_crates(("nonexistent-crate",))
        res = subprocess.run(
            [sys.executable, str(SCRIPT), "--dry-run"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        for crate in mod.EXCLUDED_CRATES:
            self.assertIn(f"[{crate}:clippy]", res.stdout)


if __name__ == "__main__":
    unittest.main()
