"""Keep product comparisons out of tracked Hex files and paths."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import product_language as language


class ProductLanguageTests(unittest.TestCase):
    def test_checks_names_in_text_identifiers_and_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            for path, content in (
                ("editor.rs", b"fn works_like_mockworkstation() {}"),
                ("guide.md", b"# Hex\n\nMock   Sequencer"),
                ("mockworkstation.json", b"{}"),
                ("valid.rs", b"let label = mockworkstations; assert_mock!((sequencer, 1));"),
                ("icon.png", b"\0mockworkstation"),
            ):
                (root / path).write_bytes(content)
            subprocess.run(["git", "add", "."], cwd=root, check=True)
            (root / "untracked.txt").write_text("mockworkstation")
            with patch.multiple(
                language,
                NAMES={language.fingerprint(b"mockworkstation")},
                PAIRS={(language.fingerprint(b"mock"), language.fingerprint(b"sequencer"))},
            ):
                self.assertCountEqual(language.violations(root), [
                    "editor.rs:1", "guide.md:3", "mockworkstation.json", "untracked.txt:1",
                ])

    def test_detects_camel_case_names_and_ignores_longer_words(self):
        pair = (language.fingerprint(b"mock"), language.fingerprint(b"sequencer"))
        with patch.object(language, "PAIRS", {pair}):
            self.assertEqual(language.first_reference(b"\nHexMockSequencerDevice"), 2)
            self.assertIsNone(language.first_reference(b"HexMockSequencers"))

    def test_manual_keeps_stricter_checks_for_ordinary_words(self):
        with patch.object(language, "MANUAL_ONLY", {language.fingerprint(b"example")}):
            self.assertIsNone(language.first_reference(b"example"))
            self.assertEqual(language.first_reference(b"Example", manual=True), 1)

    def test_only_dedicated_grouped_design_studies_allow_comparisons(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            studies = root / "docs/design/research"
            studies.mkdir(parents=True)
            group = "Mockstation and Samplebox"
            (studies / "comparison.md").write_text(group)
            (studies / "single.md").write_text("Mockstation and MOCKSTATION")
            (studies / "example.rs").write_text(group)
            (studies.parent / "brief.md").write_text(group)
            with patch.object(language, "NAMES", {
                language.fingerprint(b"mockstation"), language.fingerprint(b"samplebox"),
            }):
                self.assertCountEqual(language.violations(root), [
                    "docs/design/research/single.md:1", "docs/design/research/example.rs:1",
                    "docs/design/brief.md:1",
                ])
                self.assertEqual(language.first_reference(group.encode(), manual=True), 1)
