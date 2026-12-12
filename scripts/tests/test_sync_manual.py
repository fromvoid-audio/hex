"""Unit tests for scripts/sync-manual.py (AI manual sync and ship release gate)."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "sync_manual_fixture",
    Path(__file__).resolve().parents[1] / "sync-manual.py",
)
sync_manual = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(sync_manual)


SAMPLE_MANUAL = """# welcome to hex

hex is a native music application. see [standout features](#standout-features-how-hex-differs-from-other-daws).

# what's new in hex

release history for hex.

## what's new in 0.1.0

### highlights

- initial alpha release of hex on macos apple silicon.

# standout features: how hex differs from other daws

hex combines hybrid tracks and first-class arrangement sections.

# first steps

open hex and create a project.

# arrangement view

arrange clips along the timeline.

# browser and tagging

> [early / underdeveloped] browser tagging currently applies to samples only.

# instruments and effects

built-in instruments and audio effects.

# keyboard shortcut reference

| action | shortcut |
| --- | --- |
| play or stop | `space` |

# development maturity, known limitations and roadmap gaps

- **modulators** `[early / underdeveloped]`: device-local only.
"""


def init_git_repo(root: Path) -> str:
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    subprocess.run(["git", "config", "user.name", "Test User"], cwd=root, check=True)
    subprocess.run(["git", "config", "user.email", "test@example.invalid"], cwd=root, check=True)
    (root / "docs/manual").mkdir(parents=True, exist_ok=True)
    (root / "docs/manual/manual.md").write_text(SAMPLE_MANUAL, encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=root, check=True)
    subprocess.run(["git", "commit", "-qm", "initial manual"], cwd=root, check=True)
    return sync_manual.git_output(root, "rev-parse", "HEAD")


class SyncManualTests(unittest.TestCase):
    def test_verify_manual_accepts_valid_and_catches_regressions(self):
        self.assertEqual(sync_manual.verify_manual_content(SAMPLE_MANUAL, version="0.1.0"), [])

        # Missing version in what's new.
        errs = sync_manual.verify_manual_content(SAMPLE_MANUAL, version="0.1.2")
        self.assertTrue(any("what's new in 0.1.2" in e for e in errs))

        # Uppercase heading outside code spans must fail.
        bad_case = SAMPLE_MANUAL.replace("# arrangement view", "# Arrangement View")
        errs = sync_manual.verify_manual_content(bad_case, version="0.1.0")
        self.assertTrue(any("lowercase" in e for e in errs))

        # Code span inside heading is allowed to retain exact case.
        code_heading = SAMPLE_MANUAL.replace("# arrangement view", "# arrangement view (`TrackId`)")
        self.assertEqual(sync_manual.verify_manual_content(code_heading, version="0.1.0"), [])

        # Broken internal anchor link must fail.
        broken_link = SAMPLE_MANUAL + "\nsee [missing](#nonexistent-anchor).\n"
        errs = sync_manual.verify_manual_content(broken_link, version="0.1.0")
        self.assertTrue(any("broken internal anchor" in e for e in errs))

        # Removing all [early / underdeveloped] markers must fail.
        no_marker = SAMPLE_MANUAL.replace("[early / underdeveloped]", "partial")
        errs = sync_manual.verify_manual_content(no_marker, version="0.1.0")
        self.assertTrue(any("[early / underdeveloped]" in e for e in errs))

        # Naming commercial DAWs must fail.
        brand_leak = SAMPLE_MANUAL + "\nhex replaces ableton live.\n"
        errs = sync_manual.verify_manual_content(brand_leak, version="0.1.0")
        self.assertTrue(any("commercial daws" in e for e in errs))

    def test_upsert_whats_new_preserves_older_versions_newest_first(self):
        updated = sync_manual.upsert_whats_new(
            SAMPLE_MANUAL,
            "0.1.1",
            "### highlights\n\n- added focal points and new native effects.",
        )
        idx_011 = updated.index("## what's new in 0.1.1")
        idx_010 = updated.index("## what's new in 0.1.0")
        self.assertLess(idx_011, idx_010)
        self.assertIn("initial alpha release of hex", updated)
        self.assertEqual(sync_manual.verify_manual_content(updated, version="0.1.1"), [])

        # Re-upserting 0.1.1 replaces only 0.1.1 and keeps 0.1.0 intact.
        replaced = sync_manual.upsert_whats_new(
            updated,
            "0.1.1",
            "### highlights\n\n- updated 0.1.1 summary with bounce and tuning.",
        )
        self.assertEqual(replaced.count("## what's new in 0.1.1"), 1)
        self.assertIn("updated 0.1.1 summary", replaced)
        self.assertIn("## what's new in 0.1.0", replaced)

    def test_apply_section_updates_replace_append_and_insert(self):
        updates = [
            {
                "action": "append_section",
                "target_heading": "keyboard shortcut reference",
                "content": "| zoom fit toggle | `z` |",
            },
            {
                "action": "insert_subsection",
                "target_heading": "arrangement view",
                "content": "## track focal points\n\npress `8` to mark focal ranges.",
            },
        ]
        result = sync_manual.apply_section_updates(SAMPLE_MANUAL, updates)
        self.assertIn("| zoom fit toggle | `z` |", result)
        self.assertIn("## track focal points", result)
        self.assertEqual(sync_manual.verify_manual_content(result, version="0.1.0"), [])

        with self.assertRaisesRegex(sync_manual.SyncError, "heading not found"):
            sync_manual.apply_section_updates(
                SAMPLE_MANUAL,
                [{"action": "append_section", "target_heading": "does not exist", "content": "x"}],
            )

    def test_auto_uses_only_codex(self):
        with patch.dict("os.environ", {}, clear=True), patch.object(sync_manual.shutil, "which") as which:
            which.side_effect = lambda name: name if name.startswith("/") else "/bin/" + name
            self.assertIn("ChatGPT.app/", sync_manual.detect_provider("auto", None)[1])
            which.side_effect = lambda name: None if name.startswith("/") else "/bin/" + name
            self.assertEqual(sync_manual.detect_provider("auto", None), ("codex", "/bin/codex"))
            which.side_effect = lambda name: None if name.endswith("codex") else "/bin/" + name
            with self.assertRaisesRegex(sync_manual.SyncError, "codex"):
                sync_manual.detect_provider("auto", None)

    def test_invoke_ai_parses_codex_output(self):
        payload = {
            "whats_new_markdown": "### highlights\n\n- added quantized paste in place.",
            "section_updates": [],
            "summary": "documented quantized paste.",
        }

        def fake_codex(cmd, **_kwargs):
            self.assertEqual(cmd[cmd.index("--model") + 1], "gpt-6.3-astra")
            self.assertEqual(cmd[cmd.index("-c") + 1], "model_reasoning_effort=medium")
            out_idx = cmd.index("--output-last-message") + 1
            Path(cmd[out_idx]).write_text(json.dumps(payload), encoding="utf-8")
            return SimpleNamespace(returncode=0, stdout="", stderr="")

        with patch.object(sync_manual.subprocess, "run", side_effect=fake_codex):
            parsed = sync_manual.invoke_ai("codex", "/usr/local/bin/codex", "prompt", Path("."))
            self.assertEqual(parsed, payload)

    def test_end_to_end_update_idempotency_stale_detection_and_rollback_on_bad_ai(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            head1 = init_git_repo(root)

            # Without manual-state.json, verify must fail.
            with self.assertRaisesRegex(sync_manual.SyncError, "missing docs/manual/manual-state.json"):
                sync_manual.verify_repo_docs(root, version="0.1.0", require_synced=True)

            # Bad AI output (uppercase heading) must fail and preserve original manual untouched.
            bad_ai_payload = {
                "whats_new_markdown": "### Highlights\n\n- invalid uppercase heading.",
                "section_updates": [],
                "summary": "bad",
            }
            args = sync_manual.build_parser().parse_args(
                ["update", "--version", "0.1.1", "--previous-version", "0.1.0"]
            )
            with patch.object(sync_manual, "detect_provider", return_value=("codex", "/bin/codex")), \
                    patch.object(sync_manual, "invoke_ai", return_value=bad_ai_payload):
                with self.assertRaisesRegex(sync_manual.SyncError, "failed validation"):
                    sync_manual.run_update(root, args)
            self.assertEqual((root / "docs/manual/manual.md").read_text(encoding="utf-8"), SAMPLE_MANUAL)
            self.assertFalse((root / "docs/manual/manual-state.json").exists())

            # Valid AI update writes manual + state and passes strict --require-synced verify.
            good_ai_payload = {
                "whats_new_markdown": "### highlights\n\n- added quantized paste in place (`v`) and zoom toggle (`z`).",
                "section_updates": [
                    {
                        "action": "append_section",
                        "target_heading": "keyboard shortcut reference",
                        "content": "| quantized paste in place | `v` |",
                    }
                ],
                "summary": "added 0.1.1 release highlights and shortcut.",
            }
            with patch.object(sync_manual, "detect_provider", return_value=("codex", "/bin/codex")), \
                    patch.object(sync_manual, "invoke_ai", return_value=good_ai_payload) as mock_ai:
                res = sync_manual.run_update(root, args)
                self.assertEqual(res["status"], "updated")
                self.assertEqual(mock_ai.call_count, 1)

                # Second run on same HEAD + version is idempotent and skips AI.
                res2 = sync_manual.run_update(root, args)
                self.assertEqual(res2["status"], "up_to_date")
                self.assertEqual(mock_ai.call_count, 1)

            verified = sync_manual.verify_repo_docs(root, version="0.1.1", head=head1, require_synced=True)
            self.assertEqual(verified["status"], "ok")

            # After a new commit lands, --require-synced must flag documentation as out of date.
            (root / "feature.txt").write_text("new feature\n", encoding="utf-8")
            subprocess.run(["git", "add", "feature.txt"], cwd=root, check=True)
            subprocess.run(["git", "commit", "-qm", "add new feature"], cwd=root, check=True)
            with self.assertRaisesRegex(sync_manual.SyncError, "out of date"):
                sync_manual.verify_repo_docs(root, version="0.1.1", require_synced=True)


if __name__ == "__main__":
    unittest.main()
