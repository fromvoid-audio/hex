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


SAMPLE_MANUAL = """# first steps

open hex and create a project. see [tracks](#tracks).

# tracks

press `t` to add a track.

# arrangement view

arrange clips along the timeline.

# instruments

## sine

a plain sine wave.

# audio effects

## gate

silences quiet sound.

# midi effects

# modulators

# keyboard shortcuts

| action | shortcut |
| --- | --- |
| play or stop | `space` |

# what's new in hex

## what's new in 0.1.1

### highlights

- second release with arrangement sections.
"""

SAMPLE_HISTORY = """# what's new in hex

older notes.

## what's new in 0.1.0

### highlights

- initial alpha release of hex.
"""


def init_git_repo(root: Path) -> str:
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    subprocess.run(["git", "config", "user.name", "Test User"], cwd=root, check=True)
    subprocess.run(["git", "config", "user.email", "test@example.invalid"], cwd=root, check=True)
    (root / "docs/manual").mkdir(parents=True, exist_ok=True)
    (root / "docs/manual/manual.md").write_text(SAMPLE_MANUAL, encoding="utf-8")
    (root / "docs/release-notes.md").write_text(SAMPLE_HISTORY, encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=root, check=True)
    subprocess.run(["git", "commit", "-qm", "initial manual"], cwd=root, check=True)
    return sync_manual.git_output(root, "rev-parse", "HEAD")


class SyncManualTests(unittest.TestCase):
    def test_verify_manual_accepts_valid_and_catches_regressions(self):
        self.assertEqual(sync_manual.verify_manual_content(SAMPLE_MANUAL, version="0.1.1"), [])

        # Missing version in what's new.
        errs = sync_manual.verify_manual_content(SAMPLE_MANUAL, version="0.1.2")
        self.assertTrue(any("what's new in 0.1.2" in e for e in errs))

        # Uppercase heading outside code spans must fail.
        bad_case = SAMPLE_MANUAL.replace("# arrangement view", "# Arrangement View")
        errs = sync_manual.verify_manual_content(bad_case, version="0.1.1")
        self.assertTrue(any("lowercase" in e for e in errs))

        # Code span inside heading is allowed to retain exact case.
        code_heading = SAMPLE_MANUAL.replace("# arrangement view", "# arrangement view (`TrackId`)")
        self.assertEqual(sync_manual.verify_manual_content(code_heading, version="0.1.1"), [])

        # Broken internal anchor link must fail.
        broken_link = SAMPLE_MANUAL + "\nsee [missing](#nonexistent-anchor).\n"
        errs = sync_manual.verify_manual_content(broken_link, version="0.1.1")
        self.assertTrue(any("broken internal anchor" in e for e in errs))

        # A dropped chapter must fail.
        errs = sync_manual.verify_manual_content(SAMPLE_MANUAL.replace("# modulators\n", ""), version="0.1.1")
        self.assertTrue(any("modulators" in e for e in errs))

        # Only the latest release belongs in the manual.
        errs = sync_manual.verify_manual_content(
            SAMPLE_MANUAL + "\n## what's new in 0.1.0\n\n- the first release of hex.\n", version="0.1.1")
        self.assertTrue(any("latest release" in e for e in errs))

    def test_manual_rejects_outside_product_names_without_repeating_them(self):
        # Use an invented fixture so the rule applies to tests too.
        import product_language
        marker = product_language.fingerprint(b"mockworkstation")
        with patch.object(product_language, "NAMES", {marker}):
            errors = sync_manual.verify_manual_content(
                SAMPLE_MANUAL + "\ntry MockWorkstation.\n", version="0.1.1")
        self.assertTrue(any("outside product" in error for error in errors))
        self.assertNotIn("mockworkstation", " ".join(errors).lower())

    def test_new_release_replaces_notes_and_archives_older_ones_verbatim(self):
        manual, retired = sync_manual.replace_whats_new(
            SAMPLE_MANUAL, "0.1.2", "### highlights\n\n- added focal points and new native effects.")
        self.assertNotIn("what's new in 0.1.1", manual)
        self.assertEqual(sync_manual.verify_manual_content(manual, version="0.1.2"), [])
        history = sync_manual.archive_whats_new(SAMPLE_HISTORY, retired)
        self.assertIn("## what's new in 0.1.1\n\n### highlights\n\n- second release with arrangement sections.\n", history)
        self.assertLess(history.index("in 0.1.1"), history.index("in 0.1.0"))

        # Rewriting the same release archives nothing.
        manual, retired = sync_manual.replace_whats_new(
            manual, "0.1.2", "### highlights\n\n- a tidier summary of the release.")
        self.assertEqual(retired, "")
        self.assertEqual(manual.count("## what's new in"), 1)
        self.assertEqual(sync_manual.archive_whats_new(history, retired), history)

        # A release is never archived twice.
        with self.assertRaisesRegex(sync_manual.SyncError, "already contains"):
            sync_manual.archive_whats_new(history, "## what's new in 0.1.1\n\n- again.")

    def test_prompt_reviews_the_complete_manual(self):
        changes = {"base": None, "head": "a" * 40, "commit_count": 0, "commits": [], "diff_stat": ""}
        prompt = sync_manual.build_prompt("0.1.2", "0.1.1", None, changes, SAMPLE_MANUAL)
        self.assertIn(SAMPLE_MANUAL, prompt)
        self.assertIn("new devices need a section", prompt)

    def test_apply_section_updates_replace_append_and_insert(self):
        updates = [
            {
                "action": "append_section",
                "target_heading": "keyboard shortcuts",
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
        self.assertEqual(sync_manual.verify_manual_content(result, version="0.1.1"), [])

        result = sync_manual.apply_section_updates(
            SAMPLE_MANUAL, [{"action": "remove_section", "target_heading": "gate", "content": ""}])
        self.assertNotIn("silences quiet sound", result)
        self.assertIn("# midi effects", result)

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
                sync_manual.verify_repo_docs(root, version="0.1.1", require_synced=True)

            # Bad AI output (uppercase heading) must fail and preserve original manual untouched.
            bad_ai_payload = {
                "whats_new_markdown": "### Highlights\n\n- invalid uppercase heading.",
                "section_updates": [],
                "summary": "bad",
            }
            args = sync_manual.build_parser().parse_args(
                ["update", "--version", "0.1.2", "--previous-version", "0.1.1"]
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
                        "target_heading": "keyboard shortcuts",
                        "content": "| quantized paste in place | `v` |",
                    }
                ],
                "summary": "added 0.1.2 release highlights and shortcut.",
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

            history = (root / "docs/release-notes.md").read_text(encoding="utf-8")
            self.assertIn("## what's new in 0.1.1", history)

            verified = sync_manual.verify_repo_docs(root, version="0.1.2", head=head1, require_synced=True)
            self.assertEqual(verified["status"], "ok")

            # After a new commit lands, --require-synced must flag documentation as out of date.
            (root / "feature.txt").write_text("new feature\n", encoding="utf-8")
            subprocess.run(["git", "add", "feature.txt"], cwd=root, check=True)
            subprocess.run(["git", "commit", "-qm", "add new feature"], cwd=root, check=True)
            with self.assertRaisesRegex(sync_manual.SyncError, "out of date"):
                sync_manual.verify_repo_docs(root, version="0.1.1", require_synced=True)


if __name__ == "__main__":
    unittest.main()
