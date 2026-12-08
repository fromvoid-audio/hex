"""Contract tests for scripts/check-third-party.py excluded-crate CI coverage."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import ci_plan
from hex_ci import steps as ci_steps

SCRIPT = SCRIPTS / "check-third-party.py"
SPEC = importlib.util.spec_from_file_location("check_third_party", SCRIPT)
mod = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = mod
SPEC.loader.exec_module(mod)


class ThirdPartyCiCoverageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
            cwd=ROOT,
        ))
        cls.inventory = ci_plan.cargo_inventory(metadata, ROOT)

    def test_all_six_excluded_crates_have_clippy_and_test_or_provenance_checks(self):
        self.assertEqual(
            set(mod.EXCLUDED_CRATES),
            {"hex-shm-ring", "hex-device-abi", "mts-esp-master", "cpal", "gpui", "xattr"},
        )
        macos_plan = mod.commands_for_crates(platform="darwin")
        by_crate: dict[str, set[str]] = {}
        for cmd in macos_plan:
            by_crate.setdefault(cmd.crate, set()).add(cmd.kind)
        for crate in ("hex-shm-ring", "hex-device-abi", "mts-esp-master"):
            self.assertEqual(by_crate[crate], {"test", "clippy"}, crate)
        self.assertEqual(by_crate["cpal"], {"provenance", "clippy", "test"})
        cpal_test_cmds = [cmd for cmd in macos_plan if cmd.crate == "cpal" and cmd.kind == "test"]
        for cmd in cpal_test_cmds:
            self.assertIn("--locked", cmd.argv, cmd.argv)
        cpal_tests = {cmd.argv[-1] for cmd in cpal_test_cmds}
        self.assertEqual(
            cpal_tests,
            {
                "input_disconnect_regression",
                "host_timebase_regression",
                "worker_time_constraint_regression",
                "stream_configuration_bounds_regression",
            },
        )
        self.assertEqual(by_crate["gpui"], {"provenance", "clippy"})
        self.assertEqual(by_crate["xattr"], {"provenance", "clippy", "test"})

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

    def test_third_party_cpal_and_gpui_changes_auto_schedule_third_party_and_patch_checks(self):
        cases = (
            (
                "third_party/cpal/src/host/coreaudio/macos/device.rs",
                "cpal",
                "third-party-cpal-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "cpal"),
                "cpal-patch",
                ("python3", "scripts/check-cpal-patch.py"),
                "hex-audio",
            ),
            (
                "third_party/cpal/HEX-PATCHES.md",
                "cpal",
                "third-party-cpal-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "cpal"),
                "cpal-patch",
                ("python3", "scripts/check-cpal-patch.py"),
                "hex-audio",
            ),
            (
                "third_party/cpal/hex-provenance.json",
                "cpal",
                "third-party-cpal-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "cpal"),
                "cpal-patch",
                ("python3", "scripts/check-cpal-patch.py"),
                "hex-audio",
            ),
            (
                "third_party/gpui/src/window.rs",
                "gpui",
                "third-party-gpui-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "gpui"),
                "gpui-patch",
                ("python3", "scripts/check-gpui-patch.py"),
                "hex-ui",
            ),
            (
                "third_party/gpui/HEX-PATCHES.md",
                "gpui",
                "third-party-gpui-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "gpui"),
                "gpui-patch",
                ("python3", "scripts/check-gpui-patch.py"),
                "hex-ui-kit",
            ),
            (
                "third_party/gpui/hex-patches.diff",
                "gpui",
                "third-party-gpui-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "gpui"),
                "gpui-patch",
                ("python3", "scripts/check-gpui-patch.py"),
                "hex-desktop",
            ),
            (
                "third_party/xattr/src/sys/unix.rs",
                "xattr",
                "third-party-xattr-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "xattr"),
                "xattr-patch",
                ("python3", "scripts/check-xattr-compat.py", "--provenance-only"),
                "hex-ui",
            ),
            (
                "third_party/xattr/hex-provenance.json",
                "xattr",
                "third-party-xattr-checks",
                ("python3", "scripts/check-third-party.py", "--crate", "xattr"),
                "xattr-patch",
                ("python3", "scripts/check-xattr-compat.py", "--provenance-only"),
                "hex-desktop",
            ),
        )
        for (
            changed_path,
            crate_key,
            third_party_step_id,
            third_party_argv,
            patch_step_id,
            patch_argv,
            expected_owner,
        ) in cases:
            with self.subTest(changed_path=changed_path):
                scope, affected, _ = ci_plan.classify([changed_path], self.inventory)
                self.assertEqual(scope, "rust")
                self.assertIn(expected_owner, affected)
                boundary = ci_plan.boundary_selection(
                    ROOT, [changed_path], self.inventory, affected
                )
                self.assertIn(crate_key, boundary.get("excluded_ffi_crates", ()))
                planned = ci_steps.planned_steps({
                    "scope": scope,
                    "affected_packages": affected,
                    "boundary": boundary,
                    "cargo_inventory": self.inventory,
                    "paths": [changed_path],
                })
                by_id = {step.step_id: step.argv for step in planned}
                self.assertEqual(by_id.get(third_party_step_id), third_party_argv)
                self.assertEqual(by_id.get(patch_step_id), patch_argv)

    def test_ordinary_consumer_edits_do_not_trigger_vendored_cpal_or_gpui_checks(self):
        for changed_path, skipped_step in (
            ("crates/hex-audio/src/open_outcome.rs", "third-party-cpal-checks"),
            ("crates/hex-ui/src/report.rs", "third-party-gpui-checks"),
            ("crates/hex-ui/src/report.rs", "third-party-xattr-checks"),
        ):
            with self.subTest(changed_path=changed_path):
                scope, affected, _ = ci_plan.classify([changed_path], self.inventory)
                boundary = ci_plan.boundary_selection(
                    ROOT, [changed_path], self.inventory, affected
                )
                planned = ci_steps.planned_steps({
                    "scope": scope,
                    "affected_packages": affected,
                    "boundary": boundary,
                    "cargo_inventory": self.inventory,
                    "paths": [changed_path],
                })
                self.assertNotIn(skipped_step, [step.step_id for step in planned])


if __name__ == "__main__":
    unittest.main()
